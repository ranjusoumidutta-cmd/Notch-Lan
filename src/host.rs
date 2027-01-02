//! Windows.UI.Composition hosting.
//!
//! Visual tree (bottom → top):
//!   root
//!   ├── backdrop  – HostBackdropBrush (real blur of what is behind the
//!   │               window), clipped to the notch body by a rounded-rect
//!   │               geometry that follows the animation.
//!   ├── content   – 2-buffer composition swap chain rendered with Direct2D
//!                   (fixed, small memory footprint; drawing surfaces pool
//!                   large atlas tiles and cost ~60 MB more on iGPUs).
//!   └── bars      – audio visualizer, animated entirely by the compositor
//!                   (zero CPU on our side while music plays).
//!

use std::mem::ManuallyDrop;
use windows::core::{Interface, Result, HSTRING};

use windows::Foundation::TimeSpan;
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIDevice1, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows_numerics::{Vector2, Vector3};

use crate::gfx::Gfx;
use crate::util::{Color, Rect};

pub struct Host {
    _dq: Option<DispatcherQueueController>,
    pub compositor: Compositor,
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    backdrop: SpriteVisual,
    backdrop_geom: RClip,
    backdrop_visible: bool,
    backdrop_last: [f32; 5],
    /// A second blur, for a second piece of glass.
    backdrop2: SpriteVisual,
    backdrop2_geom: RClip,
    backdrop2_visible: bool,
    backdrop2_last: [f32; 5],
    hb1: CompositionBackdropBrush,
    hb2: CompositionBackdropBrush,
    fx1: Option<CompositionEffectBrush>,
    fx2: Option<CompositionEffectBrush>,
    glass_on: bool,
    fx_failed: bool,
    lens1: Vec<LensRing>,
    lens2: Vec<LensRing>,
    lens_last1: [f32; 6],
    lens_last2: [f32; 6],
    lens_amt: f32,
    /// How much this window's pieces of glass bend at their edges (None: the setting for all of them).
    piece_amt: Option<f32>,
    /// How each piece of glass bends (by its place in the list; 0 = the usual way).
    styles: Vec<u8>,
    /// p623: how many of the first pieces are a panel that only fades (see `set_fade`).
    fade: usize,
    lens_failed: bool,
    _content: SpriteVisual,
    sbrush: CompositionSurfaceBrush,
    swapchain: IDXGISwapChain1,
    /// The picture as the memory sweep sees it (see `park_hidden`).
    park: std::rc::Rc<Park>,
    dc: ID2D1DeviceContext,
    pub size: (i32, i32),
    pub bars: Bars,
    /// Extra pieces of blur (see `set_glass`).
    glass: Vec<Glass>,
    /// The blurs and live layers of this window, for Windows' "Transparency effects" and contrast themes (see `Skins`).
    skins: std::rc::Rc<Skins>,
}

/// A window's glass as it is dressed: with Windows' "Transparency effects" off, or a contrast theme on, every piece is a solid
/// surface instead of blur (nothing behind it shows through, and nothing is filmed for it).
struct Skins {
    /// Each blur, and the brush it has while transparency is on.
    blurs: std::cell::RefCell<Vec<(SpriteVisual, CompositionBrush)>>,
    /// The live layers and their rims, over the blurs.
    live: std::cell::RefCell<Vec<Visual>>,
    /// The solid surface's colour, made the first time it is wanted.
    solid: std::cell::RefCell<Option<CompositionColorBrush>>,
    /// Its colour follows Windows' light or dark mode (the dialogs and the Siri window); everything else is dark.
    themed: bool,
    /// It changed since the pieces were last placed: they are placed afresh.
    stale: std::cell::Cell<bool>,
}

thread_local! {
    static SKINS: std::cell::RefCell<Vec<std::rc::Weak<Skins>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Windows asks for solid surfaces ("Transparency effects" off, or a contrast theme), and for stronger edges (a contrast
/// theme). Read when the app starts and when Windows says a setting changed.
static SOLID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CONTRAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn solid() -> bool {
    SOLID.load(std::sync::atomic::Ordering::Relaxed)
}

/// Windows has a contrast theme on: edges are drawn plainly.
pub fn contrast() -> bool {
    CONTRAST.load(std::sync::atomic::Ordering::Relaxed)
}

/// Windows' transparency, contrast and animation settings read again; the glass on the screen follows at once. True when
/// the first two changed.
pub fn access_changed() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    crate::glasscap::set_still(!crate::winset::animations());
    let contrast = crate::winnative::high_contrast();
    let plain = contrast || !crate::winset::transparency();
    let was = CONTRAST.swap(contrast, Relaxed);
    let changed = SOLID.swap(plain, Relaxed) != plain;
    if changed {
        crate::log!("glass: {}", if plain { "solid (Windows' transparency is off)" } else { "clear" });
        SKINS.with(|a| {
            let mut a = a.borrow_mut();
            a.retain(|s| s.strong_count() > 0);
            a.iter().filter_map(|s| s.upgrade()).for_each(|s| s.refresh());
        });
    } else if plain {
        // (Windows may have gone from light to dark: the solid surfaces that follow it do too)
        SKINS.with(|a| {
            for s in a.borrow().iter().filter_map(|s| s.upgrade()).filter(|s| s.themed) {
                let c = s.solid.borrow().as_ref().and_then(|b| b.Compositor().ok());
                let _ = c.map(|c| s.solid_brush(&c));
            }
        });
    }
    changed || was != contrast
}

impl Skins {
    fn new(hwnd: HWND) -> std::rc::Rc<Self> {
        let themed = matches!(
            crate::glasscap::win_kind(hwnd.0 as isize).as_str(),
            "DynamicNotch.Alert" | "DynamicNotch.SiriChat"
        );
        let s = std::rc::Rc::new(Self {
            blurs: Default::default(),
            live: Default::default(),
            solid: Default::default(),
            themed,
            stale: std::cell::Cell::new(false),
        });
        SKINS.with(|a| {
            let mut a = a.borrow_mut();
            a.retain(|s| s.strong_count() > 0);
            a.push(std::rc::Rc::downgrade(&s));
        });
        s
    }

    /// Gives a blur its brush: `b`, or the solid surface while Windows asks for that.
    fn dress(&self, v: &SpriteVisual, b: &CompositionBrush) -> Result<()> {
        let mut blurs = self.blurs.borrow_mut();
        match blurs.iter_mut().find(|e| e.0 == *v) {
            Some(e) => e.1 = b.clone(),
            None => blurs.push((v.clone(), b.clone())),
        }
        if solid() {
            v.SetBrush(&self.solid_brush(&v.Compositor()?)?)
        } else {
            v.SetBrush(b)
        }
    }

    fn solid_brush(&self, c: &Compositor) -> Result<CompositionColorBrush> {
        let (r, g, b) = if self.themed && crate::winset::light_now() { (246, 246, 248) } else { (30u8, 30u8, 32u8) };
        let col = windows::UI::Color { A: 255, R: r, G: g, B: b };
        let mut s = self.solid.borrow_mut();
        if let Some(b) = s.as_ref() {
            b.SetColor(col)?;
            return Ok(b.clone());
        }
        let b = c.CreateColorBrushWithColor(col)?;
        *s = Some(b.clone());
        Ok(b)
    }

    fn refresh(&self) {
        self.stale.set(true);
        let now: Vec<(SpriteVisual, CompositionBrush)> = self.blurs.borrow().clone();
        for (v, b) in &now {
            let _ = self.dress(v, b);
        }
        if solid() {
            // (they come back the next time their window places its glass)
            for v in self.live.borrow().iter() {
                let _ = v.SetIsVisible(false);
            }
        }
    }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// p591: a rounded clip for a piece of glass with smooth (anti-aliased) edges. Windows' geometric clips have hard,
/// stair-stepped edges, which showed as pixelated corners on the Siri panel and window; the rectangle clip with rounded
/// corners (Windows 10 2004 and later) is smoothed. Older Windows keeps the geometric clip. It takes the same calls as
/// the rounded rectangle it stands in for (offset, size, corner radius).
pub(crate) struct RClip {
    rc: Option<RectangleClip>,
    geo: Option<CompositionRoundedRectangleGeometry>,
    /// x, y, w, h, radius
    st: std::cell::Cell<[f32; 5]>,
}

#[allow(non_snake_case)]
impl RClip {
    fn attach(c: &Compositor, v: &SpriteVisual) -> Result<RClip> {
        if let Ok(rc) = c.CreateRectangleClip() {
            if v.SetClip(&rc).is_ok() {
                return Ok(RClip { rc: Some(rc), geo: None, st: std::cell::Cell::new([0.0; 5]) });
            }
        }
        let g = c.CreateRoundedRectangleGeometry()?;
        v.SetClip(&c.CreateGeometricClipWithGeometry(&g)?)?;
        Ok(RClip { rc: None, geo: Some(g), st: std::cell::Cell::new([0.0; 5]) })
    }

    fn apply(&self) -> Result<()> {
        let [x, y, w, h, r] = self.st.get();
        if let Some(rc) = &self.rc {
            rc.SetLeft(x)?;
            rc.SetTop(y)?;
            rc.SetRight(x + w.max(0.0))?;
            rc.SetBottom(y + h.max(0.0))?;
            let r = r.clamp(0.0, (w.min(h) * 0.5).max(0.0));
            rc.SetTopLeftRadius(v2(r, r))?;
            rc.SetTopRightRadius(v2(r, r))?;
            rc.SetBottomRightRadius(v2(r, r))?;
            rc.SetBottomLeftRadius(v2(r, r))?;
        }
        Ok(())
    }

    fn SetOffset(&self, o: Vector2) -> Result<()> {
        if let Some(g) = &self.geo {
            return g.SetOffset(o);
        }
        let mut st = self.st.get();
        st[0] = o.X;
        st[1] = o.Y;
        self.st.set(st);
        self.apply()
    }

    fn SetSize(&self, sz: Vector2) -> Result<()> {
        if let Some(g) = &self.geo {
            return g.SetSize(sz);
        }
        let mut st = self.st.get();
        st[2] = sz.X;
        st[3] = sz.Y;
        self.st.set(st);
        self.apply()
    }

    fn SetCornerRadius(&self, r: Vector2) -> Result<()> {
        if let Some(g) = &self.geo {
            return g.SetCornerRadius(r);
        }
        let mut st = self.st.get();
        st[4] = r.X;
        self.st.set(st);
        self.apply()
    }
}

impl Host {
    pub fn new(hwnd: HWND, gfx: &Gfx, w: i32, h: i32) -> Result<Self> {
        Self::build(hwnd, gfx, w, h, None)
    }

    /// Another window drawn with the compositor of the first one (the dock).
    pub fn new_shared(hwnd: HWND, gfx: &Gfx, w: i32, h: i32, compositor: Compositor) -> Result<Self> {
        Self::build(hwnd, gfx, w, h, Some(compositor))
    }

    fn build(hwnd: HWND, gfx: &Gfx, w: i32, h: i32, shared: Option<Compositor>) -> Result<Self> {
        unsafe {
            let (dq, compositor) = match shared {
                Some(c) => (None, c),
                None => {
                    let dq = CreateDispatcherQueueController(DispatcherQueueOptions {
                        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                        threadType: DQTYPE_THREAD_CURRENT,
                        apartmentType: DQTAT_COM_NONE,
                    })?;
                    (Some(dq), Compositor::new()?)
                }
            };
            let desktop: ICompositorDesktopInterop = compositor.cast()?;
            let target = desktop.CreateDesktopWindowTarget(hwnd, true)?;
            let root = compositor.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            target.SetRoot(&root)?;
            crate::glasscap::register(root.as_raw() as usize, hwnd);
            // p621: what this app shows comes and goes by itself: Windows does not move it as well (a window with a title bar, as
            // Settings, it does)
            {
                use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
                use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_CAPTION};
                let on = windows::core::BOOL(1);
                if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 != WS_CAPTION.0 {
                    let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as _, 4);
                }
            }

            // Blurred backdrop
            let skins = Skins::new(hwnd);
            let backdrop = compositor.CreateSpriteVisual()?;
            let brush = compositor.CreateHostBackdropBrush()?;
            skins.dress(&backdrop, &brush.cast()?)?;
            backdrop.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            let backdrop_geom = RClip::attach(&compositor, &backdrop)?;
            backdrop.SetIsVisible(false)?;
            root.Children()?.InsertAtTop(&backdrop)?;
            let backdrop2 = compositor.CreateSpriteVisual()?;
            let brush2 = compositor.CreateHostBackdropBrush()?;
            skins.dress(&backdrop2, &brush2.cast()?)?;
            backdrop2.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            let backdrop2_geom = RClip::attach(&compositor, &backdrop2)?;
            backdrop2.SetIsVisible(false)?;
            root.Children()?.InsertAtTop(&backdrop2)?;

            // Direct2D content
            let swapchain = create_swapchain(gfx, w, h)?;
            let park = std::rc::Rc::new(Park {
                hwnd: hwnd.0 as isize,
                swapchain: std::cell::RefCell::new(swapchain.clone()),
                size: std::cell::Cell::new((w, h)),
                parked: std::cell::Cell::new(false),
                hidden_since: std::cell::Cell::new(None),
            });
            PARKS.with(|p| p.borrow_mut().push(std::rc::Rc::downgrade(&park)));
            let interop: ICompositorInterop = compositor.cast()?;
            let surface = interop.CreateCompositionSurfaceForSwapChain(&swapchain)?;
            let sbrush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
            let dc = gfx.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            sbrush.SetStretch(CompositionStretch::None)?;
            sbrush.SetHorizontalAlignmentRatio(0.0)?;
            sbrush.SetVerticalAlignmentRatio(0.0)?;
            let content = compositor.CreateSpriteVisual()?;
            content.SetBrush(&sbrush)?;
            content.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            root.Children()?.InsertAtTop(&content)?;

            let bars = Bars::new(&compositor)?;
            root.Children()?.InsertAtTop(&bars.root)?;

            Ok(Self {
                _dq: dq,
                compositor,
                _target: target,
                _root: root,
                backdrop,
                backdrop_geom,
                backdrop_visible: false,
                backdrop_last: [f32::NAN; 5],
                backdrop2,
                backdrop2_geom,
                backdrop2_visible: false,
                backdrop2_last: [f32::NAN; 5],
                hb1: brush.clone(),
                hb2: brush2.clone(),
                fx1: None,
                fx2: None,
                glass_on: false,
                fx_failed: false,
                lens1: Vec::new(),
                lens2: Vec::new(),
                lens_last1: [f32::NAN; 6],
                lens_last2: [f32::NAN; 6],
                lens_amt: 0.0,
                piece_amt: None,
                styles: Vec::new(),
                fade: 0,
                lens_failed: false,
                _content: content,
                sbrush,
                swapchain,
                park,
                dc,
                size: (w, h),
                bars,
                glass: Vec::new(),
                skins,
            })
        }
    }

    pub fn resize(&mut self, w: i32, h: i32) -> Result<()> {
        if (w, h) != self.size {
            // (put away: it gets the new size when it next draws)
            if !self.park.parked.get() {
                unsafe {
                    self.swapchain.ResizeBuffers(
                        2,
                        w as u32,
                        h as u32,
                        DXGI_FORMAT_UNKNOWN,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                }
            }
            self.size = (w, h);
            self.park.size.set((w, h));
        }
        Ok(())
    }

    /// Begin drawing into the back buffer. Returns the DC and the pixel
    /// offset of the drawable area (always 0,0 for a swap chain).
    pub fn begin_draw(&self) -> Result<(ID2D1DeviceContext, POINT)> {
        // (where the pointer was in the window drawn before is nothing to this one: it says so itself after this, or the
        // light on its glass comes from above)
        crate::gfx::set_pointer(None);
        crate::gfx::set_ink(0.0);
        // (p624: the grey tint is asked for by the windows that have it)
        crate::menubar::grey_off();
        // (p625: whether this window's glass is over something very dark)
        crate::gfx::set_deep(crate::glasscap::deep(self.park.hwnd));
        // (p627: and of which colour its glass is, for its rims)
        crate::gfx::set_over(crate::glasscap::over(self.park.hwnd));
        LAST_DRAW.store(ms_now(), std::sync::atomic::Ordering::Relaxed);
        self.unpark()?;
        unsafe {
            let buf: IDXGISurface = self.swapchain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let target = self.dc.CreateBitmapFromDxgiSurface(&buf, Some(&props))?;
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
        }
        Ok((self.dc.clone(), POINT::default()))
    }

    fn unpark(&self) -> Result<()> {
        // (its buffers were put away while it was hidden: they come back first)
        if self.park.parked.get() {
            let (w, h) = self.size;
            unsafe {
                self.swapchain.ResizeBuffers(
                    2,
                    w.max(1) as u32,
                    h.max(1) as u32,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            self.park.parked.set(false);
        }
        Ok(())
    }

    /// p617: the picture that is shown next, to be drawn into by something other than Direct2D (then `show`).
    pub fn buffer(&self) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        LAST_DRAW.store(ms_now(), std::sync::atomic::Ordering::Relaxed);
        self.unpark()?;
        unsafe { self.swapchain.GetBuffer(0) }
    }

    pub fn show(&self) -> Result<()> {
        unsafe { self.swapchain.Present(0, DXGI_PRESENT(0)).ok() }
    }

    pub fn end_draw(&self) -> Result<()> {
        crate::gfx::set_ink(0.0);
        unsafe {
            let r = self.dc.EndDraw(None, None);
            // drop the back buffer reference so ResizeBuffers keeps working
            self.dc.SetTarget(None);
            r?;
            self.swapchain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    /// Replace the render context. A D2D device context keeps glyph caches
    /// and scratch buffers alive; dropping it when the notch goes idle hands
    /// that memory back (tens of MB on integrated GPUs).
    pub fn reset_dc(&mut self, gfx: &Gfx) {
        if let Ok(dc) = unsafe { gfx.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) } {
            self.dc = dc;
        }
    }

    /// After a device loss: rebuild the swap chain on the new device.
    pub fn set_rendering_device(&mut self, gfx: &Gfx) -> Result<()> {
        unsafe {
            let (w, h) = self.size;
            let swapchain = create_swapchain(gfx, w, h)?;
            let interop: ICompositorInterop = self.compositor.cast()?;
            let surface = interop.CreateCompositionSurfaceForSwapChain(&swapchain)?;
            self.sbrush.SetSurface(&surface)?;
            self.dc = gfx.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            self.swapchain = swapchain;
            *self.park.swapchain.borrow_mut() = self.swapchain.clone();
            self.park.parked.set(false);
        }
        Ok(())
    }

    /// Position the blur behind the notch body (pixel coordinates).
    /// The rounded rect extends above the window so only the bottom corners are round.
    pub fn set_backdrop(&mut self, body_px: Rect, radius_px: f32, opacity: f32) {
        let visible = opacity > 0.002;
        if visible != self.backdrop_visible {
            let _ = self.backdrop.SetIsVisible(visible);
            self.backdrop_visible = visible;
        }
        if !visible {
            return;
        }
        let r = radius_px.max(0.0);
        let now = [body_px.x, body_px.y, body_px.w, body_px.h, r + opacity * 1000.0];
        if now == self.backdrop_last {
            return;
        }
        self.backdrop_last = now;
        let _ = self.backdrop_geom.SetOffset(v2(body_px.x, body_px.y - r));
        let _ = self.backdrop_geom.SetSize(v2(body_px.w, body_px.h + r));
        let _ = self.backdrop_geom.SetCornerRadius(v2(r, r));
        let _ = self.backdrop.SetOpacity(opacity);
    }
}

impl Host {
    /// The second blur (pixel coordinates, all four corners round); `opacity` 0 hides it.
    pub fn set_backdrop2_rounded(&mut self, body_px: Rect, radius_px: f32, opacity: f32) {
        self.lens_place(2, body_px, radius_px, opacity);
        let visible = opacity > 0.002;
        if visible != self.backdrop2_visible {
            let _ = self.backdrop2.SetIsVisible(visible);
            self.backdrop2_visible = visible;
        }
        if !visible {
            return;
        }
        let r = radius_px.max(0.0);
        let now = [body_px.x, body_px.y, body_px.w, body_px.h, r + opacity * 1000.0];
        if now == self.backdrop2_last {
            return;
        }
        self.backdrop2_last = now;
        let _ = self.backdrop2_geom.SetOffset(v2(body_px.x, body_px.y));
        let _ = self.backdrop2_geom.SetSize(v2(body_px.w, body_px.h));
        let _ = self.backdrop2_geom.SetCornerRadius(v2(r, r));
        let _ = self.backdrop2.SetOpacity(opacity);
    }
}

impl Host {
    /// The blur behind a bar with all four corners round (pixel coordinates).
    pub fn set_backdrop_rounded(&mut self, body_px: Rect, radius_px: f32, opacity: f32) {
        self.lens_place(1, body_px, radius_px, opacity);
        let visible = opacity > 0.002;
        if visible != self.backdrop_visible {
            let _ = self.backdrop.SetIsVisible(visible);
            self.backdrop_visible = visible;
        }
        if !visible {
            return;
        }
        let r = radius_px.max(0.0);
        let now = [body_px.x, body_px.y, body_px.w, body_px.h, r + opacity * 1000.0];
        if now == self.backdrop_last {
            return;
        }
        self.backdrop_last = now;
        let _ = self.backdrop_geom.SetOffset(v2(body_px.x, body_px.y));
        let _ = self.backdrop_geom.SetSize(v2(body_px.w, body_px.h));
        let _ = self.backdrop_geom.SetCornerRadius(v2(r, r));
        let _ = self.backdrop.SetOpacity(opacity);
    }
}

// -- memory: hidden windows put their pictures away, and an idle app hands its pages back ---------------------------------

/// A window's picture as the memory sweep sees it: its window, its swap chain, the size it should have, whether its buffers are
/// put away (1 x 1) and since when the window has been hidden.
struct Park {
    hwnd: isize,
    swapchain: std::cell::RefCell<IDXGISwapChain1>,
    size: std::cell::Cell<(i32, i32)>,
    parked: std::cell::Cell<bool>,
    hidden_since: std::cell::Cell<Option<std::time::Instant>>,
}

thread_local! {
    static PARKS: std::cell::RefCell<Vec<std::rc::Weak<Park>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// When anything was last drawn, and when the app last handed its pages back (ms since the app started).
static LAST_DRAW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TRIMMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SWEEPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn ms_now() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// Every 15 seconds (from the app): a window hidden for 20 seconds puts its picture's buffers away (it gets them back the
/// next time it draws, before it shows); after 45 seconds with nothing drawn, the app hands its unused pages back to Windows
/// (at most every 5 minutes); and every 2 minutes the memory is written to notch.log.
pub fn park_hidden(gfx: &Gfx) {
    use std::sync::atomic::Ordering::Relaxed;
    let now = std::time::Instant::now();
    let (mut put_away, mut kept_mb, mut windows) = (0u32, 0f64, 0u32);
    PARKS.with(|ps| {
        let mut ps = ps.borrow_mut();
        ps.retain(|w| w.strong_count() > 0);
        for w in ps.iter() {
            let Some(p) = w.upgrade() else { continue };
            windows += 1;
            let visible =
                unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(p.hwnd as *mut _)).as_bool() };
            let (pw, ph) = p.size.get();
            if visible {
                p.hidden_since.set(None);
            } else {
                let since = p.hidden_since.get().unwrap_or(now);
                p.hidden_since.set(Some(since));
                if !p.parked.get() && now.duration_since(since).as_secs() >= 20 && pw * ph > 128 * 128 {
                    let ok = unsafe {
                        p.swapchain
                            .borrow()
                            .ResizeBuffers(2, 1, 1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                            .is_ok()
                    };
                    if ok {
                        p.parked.set(true);
                    }
                }
            }
            if p.parked.get() {
                put_away += 1;
            } else {
                kept_mb += (pw.max(1) as f64) * (ph.max(1) as f64) * 8.0 / 1_048_576.0;
            }
        }
    });
    // nothing drawn for 45 seconds: the pages the app does not use go back to Windows (once per quiet spell, at most every 5
    // minutes; what is used again comes back from memory at once)
    let t = ms_now();
    let last = LAST_DRAW.load(Relaxed);
    let trimmed = TRIMMED.load(Relaxed);
    if t.saturating_sub(last) > 45_000 && trimmed < last && t.saturating_sub(trimmed) > 300_000 {
        TRIMMED.store(t, Relaxed);
        unsafe {
            let _ = windows::Win32::System::Memory::SetProcessWorkingSetSizeEx(
                windows::Win32::System::Threading::GetCurrentProcess(),
                usize::MAX,
                usize::MAX,
                windows::Win32::System::Memory::SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
            );
        }
    }
    // every 2 minutes (and the first time): how much memory the app uses, and where, in notch.log
    if SWEEPS.fetch_add(1, Relaxed) % 8 == 0 {
        memory_report(gfx, windows, put_away, kept_mb);
    }
}

/// One line in notch.log: the app's own memory (what Task Manager shows is about "in use"), the graphics memory it holds, and
/// the windows' pictures.
fn memory_report(gfx: &Gfx, windows: u32, put_away: u32, kept_mb: f64) {
    use windows::Win32::Graphics::Dxgi::{
        IDXGIAdapter3, IDXGIDevice, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO,
    };
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    let mb = |b: usize| b as f64 / 1_048_576.0;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let _ = unsafe {
        GetProcessMemoryInfo(
            windows::Win32::System::Threading::GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    let (mut own, mut shared) = (0u64, 0u64);
    if let Ok(a) =
        gfx.d3d.cast::<IDXGIDevice>().and_then(|d| unsafe { d.GetAdapter() }).and_then(|a| a.cast::<IDXGIAdapter3>())
    {
        let mut i = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        if unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut i) }.is_ok() {
            own = i.CurrentUsage;
        }
        let mut i = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        if unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut i) }.is_ok() {
            shared = i.CurrentUsage;
        }
    }
    crate::log!(
        "memory: private {:.0} MB, in use {:.0} MB (peak {:.0} MB), graphics {:.0} MB own + {:.0} MB shared, window pictures {:.0} MB ({} windows, {} put away)",
        mb(c.PrivateUsage),
        mb(c.WorkingSetSize),
        mb(c.PeakWorkingSetSize),
        own as f64 / 1_048_576.0,
        shared as f64 / 1_048_576.0,
        kept_mb,
        windows,
        put_away
    );
}

unsafe fn create_swapchain(gfx: &Gfx, w: i32, h: i32) -> Result<IDXGISwapChain1> {
    let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: w.max(1) as u32,
        Height: h.max(1) as u32,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    let sc = factory.CreateSwapChainForComposition(&gfx.d3d, &desc, None)?;
    if let Ok(d) = gfx.d3d.cast::<IDXGIDevice1>() {
        let _ = d.SetMaximumFrameLatency(1);
    }
    Ok(sc)
}

// ---------------------------------------------------------------------------
// Visualizer bars
// ---------------------------------------------------------------------------

const BAR_COUNT: usize = 4;
/// p636: the Droppy look's wave has six.
const BAR_MOST: usize = 6;

pub struct Bars {
    compositor: Compositor,
    pub root: ContainerVisual,
    shape: ShapeVisual,
    geoms: Vec<CompositionRoundedRectangleGeometry>,
    /// One brush a bar: the Droppy look's go from one colour to another.
    brushes: Vec<CompositionColorBrush>,
    /// How many bars there are, and the two colours (the same one twice for the other looks).
    count: usize,
    far: Color,
    playing: bool,
    dims: (f32, f32),
    color: Color,
    visible: bool,
}

impl Bars {
    fn new(c: &Compositor) -> Result<Self> {
        let root = c.CreateContainerVisual()?;
        let shape = c.CreateShapeVisual()?;
        let mut brushes = Vec::new();
        let mut geoms = Vec::new();
        for _ in 0..BAR_MOST {
            let brush = c.CreateColorBrushWithColor(windows::UI::Color { A: 255, R: 255, G: 255, B: 255 })?;
            let g = c.CreateRoundedRectangleGeometry()?;
            let s = c.CreateSpriteShapeWithGeometry(&g)?;
            s.SetFillBrush(&brush)?;
            shape.Shapes()?.Append(&s)?;
            geoms.push(g);
            brushes.push(brush);
        }
        root.Children()?.InsertAtTop(&shape)?;
        root.SetIsVisible(false)?;
        Ok(Self {
            compositor: c.clone(),
            root,
            shape,
            geoms,
            brushes,
            count: BAR_COUNT,
            far: Color::white(1.0),
            playing: false,
            dims: (0.0, 0.0),
            color: Color::white(1.0),
            visible: false,
        })
    }

    pub fn hide(&mut self) {
        if self.visible {
            let _ = self.root.SetIsVisible(false);
            self.visible = false;
        }
    }

    /// Place the bars inside `r` (pixels) with the given opacity.
    pub fn update(&mut self, r: Rect, color: Color, opacity: f32, playing: bool) {
        self.place(r, (color, color), BAR_COUNT, opacity, playing);
    }

    /// p636: the Droppy look's wave: six thin bars whose colours go from `a` (left) to `b`.
    pub fn update_wave(&mut self, r: Rect, a: Color, b: Color, opacity: f32, playing: bool) {
        self.place(r, (a, b), BAR_MOST, opacity, playing);
    }

    fn place(&mut self, r: Rect, (color, far): (Color, Color), count: usize, opacity: f32, playing: bool) {
        if opacity <= 0.003 || r.w < 2.0 {
            self.hide();
            return;
        }
        if !self.visible {
            let _ = self.root.SetIsVisible(true);
            self.visible = true;
        }
        let _ = self.root.SetOffset(Vector3 { X: r.x, Y: r.y, Z: 0.0 });
        let _ = self.root.SetOpacity(opacity);
        if color != self.color || far != self.far {
            self.color = color;
            self.far = far;
            let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            for (i, b) in self.brushes.iter().enumerate() {
                let c = color.lerp(far, i as f32 / (BAR_MOST - 1) as f32);
                let _ = b.SetColor(windows::UI::Color { A: 255, R: to8(c.r), G: to8(c.g), B: to8(c.b) });
            }
        }
        let dims = ((r.w * 2.0).round() / 2.0, (r.h * 2.0).round() / 2.0);
        if dims != self.dims || playing != self.playing || count != self.count {
            self.count = count;
            self.dims = dims;
            self.playing = playing;
            let _ = self.shape.SetSize(Vector2 { X: dims.0, Y: dims.1 });
            let _ = self.rebuild();
        }
    }

    fn rebuild(&self) -> Result<()> {
        let (w, h) = self.dims;
        let n = self.count as f32;
        let bw = (w / (n * if self.count > BAR_COUNT { 1.62 } else { 1.9 })).max(1.0);
        let gap = (w - bw * n) / (n - 1.0);
        let min_h = bw.max(h * 0.18);
        // Pseudo-random but stable patterns per bar.
        const PATTERNS: [[f32; 6]; BAR_MOST] = [
            [0.35, 0.90, 0.50, 1.00, 0.40, 0.75],
            [0.80, 0.40, 1.00, 0.55, 0.95, 0.45],
            [0.50, 1.00, 0.35, 0.85, 0.60, 0.95],
            [0.95, 0.55, 0.75, 0.40, 1.00, 0.60],
            [0.45, 0.80, 0.55, 0.95, 0.35, 0.85],
            [0.70, 0.35, 0.90, 0.50, 0.80, 0.40],
        ];
        const DURATIONS: [i64; BAR_MOST] = [1150, 950, 1250, 1050, 1200, 1000];
        let size_name = HSTRING::from("Size");
        let off_name = HSTRING::from("Offset");
        for (i, g) in self.geoms.iter().enumerate() {
            let x = i as f32 * (bw + gap);
            if i >= self.count {
                let _ = g.StopAnimation(&size_name);
                g.SetSize(v2(0.0, 0.0))?;
                continue;
            }
            g.SetCornerRadius(v2(bw * 0.5, bw * 0.5))?;
            let _ = g.StopAnimation(&size_name);
            let _ = g.StopAnimation(&off_name);
            // (Windows' animation effects off: bars of uneven height that stand still say "playing")
            if !self.playing || crate::anim::still() {
                let bh = if self.playing { (h * [0.55, 0.9, 0.7, 0.45, 0.8, 0.5][i]).max(min_h) } else { min_h };
                g.SetSize(v2(bw, bh))?;
                g.SetOffset(v2(x, (h - bh) * 0.5))?;
                continue;
            }
            let size_anim = self.compositor.CreateVector2KeyFrameAnimation()?;
            let off_anim = self.compositor.CreateVector2KeyFrameAnimation()?;
            let pat = PATTERNS[i];
            let steps = pat.len();
            for (k, &f) in pat.iter().chain(std::iter::once(&pat[0])).enumerate() {
                let t = k as f32 / steps as f32;
                let bh = (h * f).max(min_h);
                size_anim.InsertKeyFrame(t, v2(bw, bh))?;
                off_anim.InsertKeyFrame(t, v2(x, (h - bh) * 0.5))?;
            }
            let dur = TimeSpan { Duration: DURATIONS[i] * 10_000 };
            size_anim.SetDuration(dur)?;
            off_anim.SetDuration(dur)?;
            size_anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            off_anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            g.StartAnimation(&size_name, &size_anim)?;
            g.StartAnimation(&off_name, &off_anim)?;
        }
        Ok(())
    }
}

/// One extra piece of blur (see `Host::set_glass`).
struct Glass {
    sprite: SpriteVisual,
    geom: RClip,
    visible: bool,
    last: [f32; 5],
    op: f32,
    /// The edge bend on this piece: the live layer over it (none until it is used), and where it was put last.
    cap: Option<CapLayer>,
    rlast: [f32; 8],
    /// p552: when it was last put under the other pieces (the count of pieces made then; 0: never)
    low: u64,
}

impl Host {
    fn make_glass(&self) -> Result<Glass> {
        let c = &self.compositor;
        let sprite = c.CreateSpriteVisual()?;
        let hb = c.CreateHostBackdropBrush()?;
        self.skins.dress(&sprite, &hb.cast()?)?;
        sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        let geom = RClip::attach(c, &sprite)?;
        sprite.SetIsVisible(false)?;
        self._root.Children()?.InsertAtBottom(&sprite)?;
        GLASS_MADE.with(|c| c.set(c.get() + 1));
        Ok(Glass {
            sprite,
            geom,
            visible: false,
            last: [f32::NAN; 5],
            op: -1.0,
            cap: None,
            rlast: [f32::NAN; 8],
            low: 0,
        })
    }

    /// Create `n` pieces of blur ahead of time, so the first panel does not wait for them.
    pub fn prewarm_glass(&mut self, n: usize) {
        while self.glass.len() < n {
            match self.make_glass() {
                Ok(g) => self.glass.push(g),
                Err(_) => break,
            }
        }
    }

    /// Pieces of blur under the content (pixel coordinates: rectangle, corner radius, opacity). Pieces past the
    /// end of the list are hidden. The top bar uses them for its panels.
    /// How the pieces of glass of the next `set_glass` bend, by their place in its list (0 the usual way, 2 like
    /// Apple's Control Center buttons); pieces past the end bend the usual way.
    /// p554: this window's big glass (not its buttons' lenses) has no bright rim.
    pub fn set_no_rim(&self, on: bool) {
        let key = self._root.as_raw() as usize;
        let mut v = NO_RIM.lock().unwrap_or_else(|p| p.into_inner());
        let at = v.iter().position(|k| *k == key);
        match (on, at) {
            (true, None) => v.push(key),
            (false, Some(i)) => {
                v.swap_remove(i);
            }
            _ => {}
        }
    }

    /// p607: piece `idx` of the next `set_glass` is on its way to `full` (pixels): its glass is made once for there, and the
    /// piece uncovers it as it grows (making it again for every size on the way takes a tenth of a second each time).
    pub fn set_grown(&mut self, piece: Option<(usize, Rect, f32)>) {
        let key = self._root.as_raw() as usize;
        // (p618: made for another place now: it is put there even if the piece itself stays as it is)
        let was = GROWN.with(|g| g.get()).filter(|g| g.0 == key).map(|g| (g.1, g.2, g.3));
        if let (Some(w), Some(n)) = (was, piece) {
            let same = w.0 == n.0 && (w.1.w, w.1.h, w.2) == (n.1.w, n.1.h, n.2);
            if let Some(g) = self.glass.get_mut(n.0).filter(|g| !same && g.rlast[0].is_finite()) {
                g.rlast[6] = f32::NAN;
            }
        }
        GROWN.with(|g| match piece {
            Some((i, r, rad)) => g.set(Some((key, i, r, rad))),
            None if g.get().is_some_and(|v| v.0 == key) => g.set(None),
            None => {}
        });
    }

    /// p623: the first `n` pieces of the next `set_glass` are one panel that only fades, in its place, all of it exactly as much as what
    /// is drawn on it (0: none). If the first of them is the blur behind all the others (style 10), its opacity is the whole panel's and
    /// each other's is only that piece's own share of it.
    pub fn set_fade(&mut self, n: usize) {
        self.fade = n;
    }

    pub fn set_glass_styles(&mut self, styles: &[u8]) {
        self.styles.clear();
        self.styles.extend_from_slice(styles);
    }

    pub fn set_glass(&mut self, shapes: &[(Rect, f32, f32)]) {
        while self.glass.len() < shapes.len() {
            match self.make_glass() {
                Ok(g) => self.glass.push(g),
                Err(_) => break,
            }
        }
        // p552: the gaps' blur (style 10) lies under every other piece of glass of the window, so the buttons are always
        // over it (a piece made since lies at the bottom: it is put under that one again)
        let made = GLASS_MADE.with(|c| c.get());
        for (i, g) in self.glass.iter_mut().enumerate() {
            let gap = self.styles.get(i).is_some_and(|s| s & 15 == 10) && shapes.get(i).is_some_and(|s| s.2 > 0.002);
            if gap && g.low != made && lower_glass(&self._root, g).is_ok() {
                g.low = made;
            }
        }
        // (Windows' transparency was turned off or on: every live layer is placed afresh)
        if self.skins.stale.replace(false) {
            self.glass.iter_mut().for_each(|g| g.rlast = [f32::NAN; 8]);
        }
        let amt = self.piece_amt.unwrap_or_else(bend_amount);
        let key = self._root.as_raw() as usize;
        let c = self.compositor.clone();
        // p623: a panel that only fades. All the glass is one picture, so the blur behind the panel shows the buttons' glass as well, and
        // with each button's own layer over it, that glass was there twice while it faded: at half way 75 % of it, under words at 50.
        // Now that one layer fades all of it, and a button's own comes over it only once it is all there.
        let stage = shapes.first().copied().filter(|s| {
            self.fade > 1
                && self.styles.first().is_some_and(|v| v & 15 == 10)
                && s.2 > 0.002
                && self.glass.first().is_some_and(|g| g.cap.is_some())
                && !solid()
                && crate::glasscap::shown(key, 0)
        });
        let has_stage = self.fade > 1 && self.styles.first().is_some_and(|v| v & 15 == 10);
        let whole = shapes.first().map_or(1.0, |s| s.2);
        for (i, g) in self.glass.iter_mut().enumerate() {
            let (r, rad, op) = shapes.get(i).copied().unwrap_or((Rect::default(), 0.0, 0.0));
            let plain = i < self.fade;
            // (its own share of the panel, and what comes of the two)
            let (mix, op) = if has_stage && plain && i > 0 { (op, op * whole) } else { (1.0, op) };
            // (however little of it shows: it is drawn, so it is there when it does)
            let op = if has_stage && plain && mix.min(whole) > 0.002 { op.max(0.0025) } else { op };
            let on = op > 0.002 && r.w > 1.0 && r.h > 1.0;
            // p552: the gaps' blur has no Windows blur under it (strong and grey: it would look milky)
            // (p579: nor the Siri orb's glass ball: it lies over the launcher's own glass, which blurs already)
            let staged = plain && i > 0 && stage.is_some_and(|s| lies_in(r, s.0, s.1));
            let base_on = on
                && !(staged && op < 0.996)
                && self.styles.get(i).map_or(true, |s| !matches!(s & 15, 3 | 10 | 11))
                && BASE_HOLD.with(|h| h.get()) != key;
            if base_on != g.visible {
                let _ = g.sprite.SetIsVisible(base_on);
                g.visible = base_on;
            }
            if !on {
                bend_piece(&c, &self.skins, key, i, g, r, rad, 0.0, 0.0, 0, None);
                continue;
            }
            // the shape and the opacity are set apart: a fade should not touch the (costly) clip
            let now = [r.x, r.y, r.w, r.h, rad];
            if now != g.last {
                g.last = now;
                let _ = g.geom.SetOffset(v2(r.x, r.y));
                let _ = g.geom.SetSize(v2(r.w, r.h));
                let _ = g.geom.SetCornerRadius(v2(rad, rad));
            }
            let style = self.styles.get(i).copied().unwrap_or(0);
            // the live glass covers Windows' blur under it. While a piece fades, both let through what is behind, and together
            // they were far more solid than the words on them (at half way 75 %, not 50): so Windows' blur holds back until
            // the end, and the glass and what is drawn on it come and go as one
            let covers = matches!(style & 15, 4..=9 | crate::glasscap::LENS) || style & 0x80 != 0;
            let live = op < 0.996 && covers && g.cap.is_some() && !solid() && crate::glasscap::shown(key, i);
            // (p623: a panel that only fades: none of it until then, so all of it fades by the same amount)
            let base_op = match live {
                true if plain => 0.0,
                true => op.powi(3),
                _ => op,
            };
            if (base_op - g.op).abs() > 0.004 {
                g.op = base_op;
                let _ = g.sprite.SetOpacity(base_op);
            }
            let amt = bend_of(style, amt);
            // (p623: how much its own layer shows, and how much of it is mixed into the glass's one picture)
            let fade = plain.then(|| match (staged, has_stage && i > 0) {
                (true, _) if mix > 0.996 => (((whole - 0.9) / 0.1).clamp(0.0, 1.0), 1.0),
                (true, _) => (0.0, mix),
                (_, true) => (whole, mix),
                _ => (op, 1.0),
            });
            bend_piece(&c, &self.skins, key, i, g, r, rad, op, amt, style, fade);
        }
        // p562: waiting live glass that is drawn now shows this frame (not only at the timer's next tick)
        unsafe { cap_check() };
        // the live picture follows the pieces at once, even while the screen behind stands still
        crate::glasscap::flush();
        // p561: and the glass's changes go to the screen in the same frame as the window's drawing
        self.commit_now();
    }

    /// p618: whether the glass for a piece this large (pixels, its corner radius) can be there at once; if not, it is worked out
    /// now, away from the drawing.
    pub fn glass_ready(&self, r: Rect, rad: f32, style: u8) -> bool {
        let amt = bend_of(style, self.piece_amt.unwrap_or_else(bend_amount));
        amt <= 0.001 || crate::glasscap::make_ready([r.x, r.y, r.w, r.h, rad, amt], style)
    }

    /// p616: this piece's live glass is on the screen now, drawn for where the piece is.
    pub fn glass_drawn(&self, idx: usize) -> bool {
        crate::glasscap::shown(self._root.as_raw() as usize, idx)
    }

    /// p559: some live glass of this window is still waiting to be drawn for the first time.
    pub fn glass_waiting(&self) -> bool {
        let key = self._root.as_raw() as usize;
        CAP_WAIT.with(|w| w.borrow().iter().any(|e| e.0 == key))
    }

    /// p559: Windows' plain blur under this window's glass is hidden (`true`) while a panel waits for its live glass.
    pub fn hold_base(&self, on: bool) {
        let key = self._root.as_raw() as usize;
        BASE_HOLD.with(|h| {
            if on {
                h.set(key);
            } else if h.get() == key {
                h.set(0);
            }
        });
    }

    /// p558: the window shows another panel: its pieces of live glass are new ones (each waits until it is drawn).
    pub fn glass_new(&self) {
        crate::glasscap::renew(self._root.as_raw() as usize);
    }

    /// p561: this frame's changes to the glass go to the screen now, with the window's own drawing (left alone, Windows
    /// put them there only once the app had a quiet moment: during an animation, the glass stood still for a few frames).
    pub fn commit_now(&self) {
        let _ = self.compositor.RequestCommitAsync();
    }

    /// The window moved (a widget being dragged): its live glass looks at the screen where the window is now.
    pub fn glass_follow(&mut self) {
        let key = self._root.as_raw() as usize;
        let Some(at) = crate::glasscap::offset(key) else { return };
        for g in &self.glass {
            if let Some((_, _, b, _, _, _, _)) = g.cap.as_ref() {
                let l = g.rlast;
                cap_look(b, Rect::new(l[0], l[1], l[2], l[3]), if l[7] > 0.0 { l[7] as u8 } else { 0 }, at);
            }
        }
        crate::glasscap::moved();
    }
}

/// p593: Windows' composition shapes round corners only as circles: the glass's hairline rim gets Apple's smooth
/// corners from an outline made by Direct2D, handed to Windows through this.
mod smooth_geo {
    use windows::core::{implement, Ref, Result};
    use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
    use windows::Win32::Foundation::E_NOTIMPL;
    use windows::Win32::Graphics::Direct2D::{ID2D1Factory, ID2D1Geometry};
    use windows::Win32::System::WinRT::Graphics::Direct2D::{IGeometrySource2DInterop, IGeometrySource2DInterop_Impl};
    use windows::UI::Composition::{CompositionPath, CompositionPathGeometry, Compositor};

    #[implement(IGeometrySource2D, IGeometrySource2DInterop)]
    struct Source(ID2D1Geometry);

    impl IGeometrySource2D_Impl for Source_Impl {}

    impl IGeometrySource2DInterop_Impl for Source_Impl {
        fn GetGeometry(&self) -> Result<ID2D1Geometry> {
            Ok(self.0.clone())
        }
        fn TryGetGeometryUsingFactory(&self, _factory: Ref<ID2D1Factory>) -> Result<ID2D1Geometry> {
            Err(E_NOTIMPL.into())
        }
    }

    /// The smooth rounded rectangle `r` (corner radius `rad`) as a composition shape's geometry.
    pub fn rounded(c: &Compositor, r: crate::util::Rect, rad: f32) -> Option<CompositionPathGeometry> {
        let g = crate::gfx::smooth_rr_geometry(r, rad, crate::gfx::SMOOTHING)?;
        let src: IGeometrySource2D = Source(g).into();
        let path = CompositionPath::Create(&src).ok()?;
        c.CreatePathGeometryWithPath(&path).ok()
    }
}

/// The optional "glassy" blur: Windows' live blur run through a saturation boost, so the colours behind the glass
/// stay rich instead of going grey. Built from a small hand-made effect graph (Windows has no ready-made one for
/// plain Win32 apps).
mod glassfx {
    use std::cell::RefCell;
    use windows::core::{implement, Interface, Result, GUID, HSTRING, PCWSTR};
    use windows::Foundation::{IPropertyValue, PropertyValue};
    use windows::Graphics::Effects::{
        IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
    };
    use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL};
    use windows::Win32::System::WinRT::Graphics::Direct2D::{
        IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
    };
    use windows::UI::Composition::{
        CompositionBackdropBrush, CompositionEffectBrush, CompositionEffectSourceParameter, Compositor,
    };

    /// CLSID_D2D1Saturation: one source, one float property (the saturation).
    const SATURATION: GUID = GUID::from_u128(0x5cb2d9cf_327d_459f_a0ce_40c0b2086bf7);
    /// p589: CLSID_D2D1GaussianBlur: properties standard deviation (0), optimization (1), border mode (2).
    const GAUSSIAN: GUID = GUID::from_u128(0x1feb6d69_2fe6_4ac9_8c58_1d7f93e7a6a5);

    /// p589: a further soft blur over Windows' own (a frostier glass, as Apple's sidebars).
    #[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
    struct Blur {
        sigma: f32,
        source: IGraphicsEffectSource,
        name: RefCell<HSTRING>,
    }

    impl IGraphicsEffect_Impl for Blur_Impl {
        fn Name(&self) -> Result<HSTRING> {
            Ok(self.name.borrow().clone())
        }
        fn SetName(&self, name: &HSTRING) -> Result<()> {
            *self.name.borrow_mut() = name.clone();
            Ok(())
        }
    }

    impl IGraphicsEffectSource_Impl for Blur_Impl {}

    impl IGraphicsEffectD2D1Interop_Impl for Blur_Impl {
        fn GetEffectId(&self) -> Result<GUID> {
            Ok(GAUSSIAN)
        }
        fn GetNamedPropertyMapping(
            &self,
            _name: &PCWSTR,
            _index: *mut u32,
            _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetPropertyCount(&self) -> Result<u32> {
            Ok(3)
        }
        fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
            match index {
                0 => PropertyValue::CreateSingle(self.sigma)?.cast(),
                // (balanced; the edges clamped, so the glass never fades out at its sides)
                1 => PropertyValue::CreateUInt32(1)?.cast(),
                _ => PropertyValue::CreateUInt32(1)?.cast(),
            }
        }
        fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
            if index == 0 {
                Ok(self.source.clone())
            } else {
                Err(E_INVALIDARG.into())
            }
        }
        fn GetSourceCount(&self) -> Result<u32> {
            Ok(1)
        }
    }

    /// p589: a brush that shows `host` (the live blur) blurred `sigma` more (p608: nothing uses it now).
    #[allow(dead_code)]
    pub fn blur_brush(c: &Compositor, host: &CompositionBackdropBrush, sigma: f32) -> Result<CompositionEffectBrush> {
        let name = HSTRING::from("backdrop");
        let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&name)?.cast()?;
        let effect: IGraphicsEffect = Blur { sigma, source, name: RefCell::new(HSTRING::new()) }.into();
        let brush = c.CreateEffectFactory(&effect)?.CreateBrush()?;
        brush.SetSourceParameter(&name, host)?;
        Ok(brush)
    }

    #[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
    struct Saturate {
        amount: f32,
        source: IGraphicsEffectSource,
        name: RefCell<HSTRING>,
    }

    impl IGraphicsEffect_Impl for Saturate_Impl {
        fn Name(&self) -> Result<HSTRING> {
            Ok(self.name.borrow().clone())
        }
        fn SetName(&self, name: &HSTRING) -> Result<()> {
            *self.name.borrow_mut() = name.clone();
            Ok(())
        }
    }

    impl IGraphicsEffectSource_Impl for Saturate_Impl {}

    impl IGraphicsEffectD2D1Interop_Impl for Saturate_Impl {
        fn GetEffectId(&self) -> Result<GUID> {
            Ok(SATURATION)
        }
        fn GetNamedPropertyMapping(
            &self,
            _name: &PCWSTR,
            _index: *mut u32,
            _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetPropertyCount(&self) -> Result<u32> {
            Ok(1)
        }
        fn GetProperty(&self, _index: u32) -> Result<IPropertyValue> {
            PropertyValue::CreateSingle(self.amount)?.cast()
        }
        fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
            if index == 0 {
                Ok(self.source.clone())
            } else {
                Err(E_INVALIDARG.into())
            }
        }
        fn GetSourceCount(&self) -> Result<u32> {
            Ok(1)
        }
    }

    /// A brush that shows `host` (the live blur) with its colours pushed to `amount` times their saturation.
    pub fn saturate_brush(
        c: &Compositor,
        host: &CompositionBackdropBrush,
        amount: f32,
    ) -> Result<CompositionEffectBrush> {
        let name = HSTRING::from("backdrop");
        let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&name)?.cast()?;
        let effect: IGraphicsEffect = Saturate { amount, source, name: RefCell::new(HSTRING::new()) }.into();
        let brush = c.CreateEffectFactory(&effect)?.CreateBrush()?;
        brush.SetSourceParameter(&name, host)?;
        Ok(brush)
    }
}

impl Host {
    /// Switches the live blur between the classic look (`false`) and the glassy one (`true`, richer colour).
    /// If the glassy brush cannot be built on this PC the classic look stays.
    pub fn set_glass_blur(&mut self, on: bool) {
        if on == self.glass_on {
            return;
        }
        if on && self.fx1.is_none() {
            if self.fx_failed {
                return;
            }
            let built = (|| -> Result<_> {
                let c = self.backdrop.Compositor()?;
                Ok((glassfx::saturate_brush(&c, &self.hb1, 1.7)?, glassfx::saturate_brush(&c, &self.hb2, 1.7)?))
            })();
            match built {
                Ok((a, b)) => {
                    self.fx1 = Some(a);
                    self.fx2 = Some(b);
                }
                Err(_) => {
                    self.fx_failed = true;
                    return;
                }
            }
        }
        self.glass_on = on;
        let put = |v: &SpriteVisual, b: Result<CompositionBrush>| {
            let _ = b.and_then(|b| self.skins.dress(v, &b));
        };
        match (on, &self.fx1, &self.fx2) {
            (true, Some(a), Some(b)) => {
                put(&self.backdrop, a.cast());
                put(&self.backdrop2, b.cast());
            }
            _ => {
                put(&self.backdrop, self.hb1.cast());
                put(&self.backdrop2, self.hb2.cast());
            }
        }
    }
}

/// The glass edge bend: Windows' live blur drawn again in thin rings toward the edge, each one magnified a little
/// more, so what is behind the glass looks pulled outward at its rim (like the bend at the edge of real glass).
mod glasslens {
    use std::cell::RefCell;
    use windows::core::{implement, Interface, Result, GUID, HSTRING, PCWSTR};
    use windows::Foundation::{IPropertyValue, PropertyValue};
    use windows::Graphics::Effects::{
        IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
    };
    use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL};
    use windows::Win32::System::WinRT::Graphics::Direct2D::{
        IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
        GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
    };
    use windows::UI::Composition::{
        CompositionBackdropBrush, CompositionEffectBrush, CompositionEffectSourceParameter, Compositor,
    };

    /// CLSID_D2D12DAffineTransform: properties interpolation mode (0), border mode (1), matrix (2), sharpness (3).
    const AFFINE: GUID = GUID::from_u128(0x6aa97485_6354_4cfc_908c_e4a74f62c96c);
    /// The name the matrix is changed by while the shape moves.
    pub const MATRIX: &str = "lens.TransformMatrix";

    #[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
    struct Affine {
        source: IGraphicsEffectSource,
        name: RefCell<HSTRING>,
    }

    impl IGraphicsEffect_Impl for Affine_Impl {
        fn Name(&self) -> Result<HSTRING> {
            Ok(self.name.borrow().clone())
        }
        fn SetName(&self, name: &HSTRING) -> Result<()> {
            *self.name.borrow_mut() = name.clone();
            Ok(())
        }
    }

    impl IGraphicsEffectSource_Impl for Affine_Impl {}

    impl IGraphicsEffectD2D1Interop_Impl for Affine_Impl {
        fn GetEffectId(&self) -> Result<GUID> {
            Ok(AFFINE)
        }
        fn GetNamedPropertyMapping(
            &self,
            name: &PCWSTR,
            index: *mut u32,
            mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
        ) -> Result<()> {
            let n = unsafe { name.to_string() }.unwrap_or_default();
            if !n.eq_ignore_ascii_case("TransformMatrix") || index.is_null() || mapping.is_null() {
                return Err(E_INVALIDARG.into());
            }
            unsafe {
                *index = 2;
                *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
            }
            Ok(())
        }
        fn GetPropertyCount(&self) -> Result<u32> {
            Ok(4)
        }
        fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
            match index {
                // linear sampling, soft edges
                0 => PropertyValue::CreateUInt32(1)?.cast(),
                1 => PropertyValue::CreateUInt32(0)?.cast(),
                // no change until the shape is placed
                2 => PropertyValue::CreateSingleArray(&[1.0, 0.0, 0.0, 1.0, 0.0, 0.0])?.cast(),
                3 => PropertyValue::CreateSingle(0.0)?.cast(),
                _ => Err(E_NOTIMPL.into()),
            }
        }
        fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
            if index == 0 {
                Ok(self.source.clone())
            } else {
                Err(E_INVALIDARG.into())
            }
        }
        fn GetSourceCount(&self) -> Result<u32> {
            Ok(1)
        }
    }

    /// A brush that shows `host` (the live blur) through a matrix that can change (`MATRIX`).
    pub fn lens_brush(
        c: &Compositor,
        host: &windows::UI::Composition::CompositionBrush,
    ) -> Result<CompositionEffectBrush> {
        let src = HSTRING::from("backdrop");
        let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&src)?.cast()?;
        let effect: IGraphicsEffect = Affine { source, name: RefCell::new(HSTRING::from("lens")) }.into();
        let names: windows_collections::IIterable<HSTRING> = vec![HSTRING::from(MATRIX)].into();
        let brush = c.CreateEffectFactoryWithProperties(&effect, &names)?.CreateBrush()?;
        brush.SetSourceParameter(&src, host)?;
        Ok(brush)
    }
}

/// How many rings the bend is drawn with (the innermost shows the blur as it is).
const LENS_RINGS: usize = 7;

impl Host {
    /// The glass edge bend for the two rounded blurs: 0 = off, 1 = the strongest. Built the first time it is used;
    /// if this PC cannot build it, the plain blur stays.
    pub fn set_glass_lens(&mut self, amount: f32) {
        let amount = amount.clamp(0.0, 1.0);
        if amount > 0.001 && self.lens1.is_empty() && !self.lens_failed {
            let built = (|| -> Result<_> {
                let c = self.backdrop.Compositor()?;
                let mut make = |base: &SpriteVisual, host: &CompositionBackdropBrush| -> Result<Vec<LensRing>> {
                    let mut out: Vec<LensRing> = Vec::with_capacity(LENS_RINGS);
                    let parent = base.Parent()?;
                    for i in 0..LENS_RINGS {
                        let v = c.CreateSpriteVisual()?;
                        v.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
                        let g = RClip::attach(&c, &v)?;
                        let b = if i + 1 < LENS_RINGS { Some(glasslens::lens_brush(&c, &host.cast()?)?) } else { None };
                        match &b {
                            Some(b) => v.SetBrush(b)?,
                            None => v.SetBrush(host)?,
                        }
                        v.SetIsVisible(false)?;
                        let below: Visual = match out.last() {
                            Some(r) => r.0.cast()?,
                            None => base.cast()?,
                        };
                        parent.Children()?.InsertAbove(&v, &below)?;
                        out.push((v, g, b));
                    }
                    Ok(out)
                };
                let a = make(&self.backdrop, &self.hb1)?;
                let b = make(&self.backdrop2, &self.hb2)?;
                Ok((a, b))
            })();
            match built {
                Ok((a, b)) => {
                    self.lens1 = a;
                    self.lens2 = b;
                }
                Err(_) => self.lens_failed = true,
            }
        }
        if (amount - self.lens_amt).abs() > 0.0005 {
            self.lens_amt = amount;
            self.lens_last1 = [f32::NAN; 6];
            self.lens_last2 = [f32::NAN; 6];
        }
    }

    /// Puts the rings of blur `which` (1 = the bar and card, 2 = the results panel) on its shape.
    fn lens_place(&mut self, which: u8, body: Rect, radius: f32, opacity: f32) {
        let glassy = if self.glass_on {
            if which == 1 {
                self.fx1.clone()
            } else {
                self.fx2.clone()
            }
        } else {
            None
        };
        let host = if which == 1 { self.hb1.clone() } else { self.hb2.clone() };
        let amt = self.lens_amt;
        let (rings, last) =
            if which == 1 { (&self.lens1, &mut self.lens_last1) } else { (&self.lens2, &mut self.lens_last2) };
        if rings.is_empty() {
            return;
        }
        let visible = opacity > 0.002 && amt > 0.001 && body.w > 4.0 && body.h > 4.0;
        let now = [
            body.x,
            body.y,
            body.w,
            body.h,
            radius,
            if visible { opacity + glassy.is_some() as u8 as f32 * 10.0 } else { -1.0 },
        ];
        if now == *last {
            return;
        }
        *last = now;
        for r in rings.iter() {
            let _ = r.0.SetIsVisible(visible);
        }
        if !visible {
            return;
        }
        // the band that bends: a quarter of the shorter side, at most 26 px
        let bezel = (body.w.min(body.h) * 0.25).min(26.0);
        let (cx, cy) = (body.x + body.w * 0.5, body.y + body.h * 0.5);
        let n = rings.len();
        for (i, (v, g, b)) in rings.iter().enumerate() {
            let t = i as f32 / (n - 1) as f32;
            let inset = bezel * t;
            let _ = g.SetOffset(v2(body.x + inset, body.y + inset));
            let _ = g.SetSize(v2((body.w - 2.0 * inset).max(1.0), (body.h - 2.0 * inset).max(1.0)));
            let rr = (radius - inset).max(0.0);
            let _ = g.SetCornerRadius(v2(rr, rr));
            let _ = v.SetOpacity(opacity);
            match b {
                Some(b) => {
                    // strongest at the rim, easing to nothing toward the middle (the curve of a convex lens edge)
                    let s = 1.0 + amt * 0.14 * (1.0 - t) * (1.0 - t);
                    let m = windows_numerics::Matrix3x2 {
                        M11: s,
                        M12: 0.0,
                        M21: 0.0,
                        M22: s,
                        M31: cx * (1.0 - s),
                        M32: cy * (1.0 - s),
                    };
                    if let Ok(p) = b.Properties() {
                        let _ = p.InsertMatrix3x2(&HSTRING::from(glasslens::MATRIX), m);
                    }
                }
                None => {
                    // the middle shows the blur as it is (the glassy one when that is on)
                    let _ = match &glassy {
                        Some(f) => v.SetBrush(f),
                        None => v.SetBrush(&host),
                    };
                }
            }
        }
    }
}

/// One ring of the edge bend: its visual, its shape, and the brush that magnifies (none for the middle).
type LensRing = (SpriteVisual, RClip, Option<CompositionEffectBrush>);

/// How many thin bands the blur under the top bar fades out over.
const FADE_STEPS: usize = 8;

thread_local! {
    /// BLUR_BANDS: the top bar's blur, per strip: one solid band of Windows' live blur and then thin bands of it that
    /// get more see-through toward the lower edge (with where they were put last and how strong).
    static FADES: std::cell::RefCell<Vec<(Vec<SpriteVisual>, [f32; 5])>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Host {
    /// Strips of Windows' live blur that are solid down to `solid` (a part of their height) and then fade out to
    /// nothing at their lower edge, so there is no line where the blur stops (pixel coordinates). Strips past the
    /// end of the list are hidden. Plain blur sprites only (the same kind as the menus'), faded by their opacity:
    /// a blur used as the source of a mask brush can come out black or not at all.
    pub fn set_blur_fade(&mut self, strips: &[Rect], solid: f32, op: f32) {
        let _ = FADES.with(|f| -> Result<()> {
            let mut f = f.borrow_mut();
            while f.len() < strips.len() {
                let mut bands = Vec::with_capacity(FADE_STEPS + 1);
                for _ in 0..=FADE_STEPS {
                    let sprite = self.compositor.CreateSpriteVisual()?;
                    self.skins.dress(&sprite, &self.compositor.CreateHostBackdropBrush()?.cast()?)?;
                    sprite.SetIsVisible(false)?;
                    self._root.Children()?.InsertAtBottom(&sprite)?;
                    bands.push(sprite);
                }
                f.push((bands, [f32::NAN; 5]));
            }
            let s = solid.clamp(0.0, 0.95);
            for (i, (bands, last)) in f.iter_mut().enumerate() {
                let r = strips.get(i).copied().unwrap_or_default();
                if op <= 0.002 || r.w <= 1.0 || r.h <= 1.0 {
                    if !last[0].is_nan() {
                        for b in bands.iter() {
                            b.SetIsVisible(false)?;
                        }
                        *last = [f32::NAN; 5];
                    }
                    continue;
                }
                let now = [r.x, r.y, r.w, r.h, op];
                if now == *last {
                    continue; // nothing moved: nothing to send to the compositor
                }
                *last = now;
                let top = (r.h * s).round();
                let step = (r.h - top) / FADE_STEPS as f32;
                for (k, b) in bands.iter().enumerate() {
                    let (y0, y1, a) = if k == 0 {
                        (0.0, top, 1.0)
                    } else {
                        let j = (k - 1) as f32;
                        let t = (j + 0.5) / FADE_STEPS as f32;
                        // smooth fall-off: strong just under the solid part, a whisper at the lower edge
                        ((top + step * j).round(), (top + step * (j + 1.0)).round(), 1.0 - t * t * (3.0 - 2.0 * t))
                    };
                    let on = y1 - y0 >= 1.0;
                    b.SetIsVisible(on)?;
                    if on {
                        b.SetOffset(Vector3 { X: r.x, Y: r.y + y0, Z: 0.0 })?;
                        b.SetSize(v2(r.w, y1 - y0))?;
                        b.SetOpacity(a * op)?;
                    }
                }
            }
            Ok(())
        });
    }
}

impl Host {
    /// GLASS_RENEW: fresh pieces of Windows' live blur (two are made if there are none yet), run through the glassy
    /// colour boost when `glassy` is on. Called when a window opens, so a blur that a compositor hiccup left black
    /// or clear is replaced instead of kept for as long as the app runs.
    pub fn renew_glass(&mut self, glassy: bool) {
        self.prewarm_glass(2);
        let c = self.compositor.clone();
        for g in self.glass.iter_mut() {
            let Ok(hb) = c.CreateHostBackdropBrush() else {
                return;
            };
            let fx = if glassy && !self.fx_failed { glassfx::saturate_brush(&c, &hb, 1.7).ok() } else { None };
            let _ = match &fx {
                Some(b) => b.cast().and_then(|b| self.skins.dress(&g.sprite, &b)),
                None => hb.cast().and_then(|b| self.skins.dress(&g.sprite, &b)),
            };
        }
    }
}

impl Host {
    /// p635: this window's pieces of glass are Windows' own blur of what is behind the window, its colours made `amount` times as strong, and
    /// nothing more: no bend, and nothing filmed for it, so a window left open costs nothing (Siri's list of chats).
    pub fn plain_glass(&mut self, amount: f32) {
        self.piece_amt = Some(0.0);
        self.prewarm_glass(1);
        let c = self.compositor.clone();
        for g in self.glass.iter_mut() {
            let Ok(hb) = c.CreateHostBackdropBrush() else { return };
            let rich = glassfx::saturate_brush(&c, &hb, amount).and_then(|b| b.cast::<CompositionBrush>());
            let _ = rich.or_else(|_| hb.cast()).and_then(|b| self.skins.dress(&g.sprite, &b));
        }
    }
}

// GLASS_BEND: the edge bend of the pieces of glass (the launcher, the menus, Control Center; the dock if asked): a
// layer over each piece showing the live picture behind it (glasscap), bent smoothly at the rim and fading into
// Windows' own blur toward the middle. The layer is only touched when its piece moves; the picture is redrawn only
// when the screen behind changes, and the capture stops when no bent glass shows.

/// The edge bend for all pieces of glass (0 - 1; the "Glass edge bend" setting), as the bits of an f32.
static BEND: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// This PC could not build the rings (they are not tried again; the plain glass stays).
static BEND_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The first rings made were written to the log (once).
static BEND_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the edge bend for all pieces of glass (from the settings).
pub fn set_bend(amount: f32) {
    let bits = amount.clamp(0.0, 1.0).to_bits();
    if BEND.swap(bits, std::sync::atomic::Ordering::Relaxed) != bits {
        crate::log!("glass bend: setting {:.2}", f32::from_bits(bits));
    }
}

fn bend_amount() -> f32 {
    f32::from_bits(BEND.load(std::sync::atomic::Ordering::Relaxed))
}

/// The edge bend setting for all pieces of glass (0 - 1).
pub fn bend_level() -> f32 {
    bend_amount()
}

/// The bend on the dock too (its own switch, off by default: the dock is open all the time, so it would keep the
/// live picture running).
static BEND_DOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_bend_dock(on: bool) {
    BEND_DOCK.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn dock_bend() -> bool {
    BEND_DOCK.load(std::sync::atomic::Ordering::Relaxed)
}

impl Host {
    /// This window's own edge bend (0 - 1) instead of the setting for all (the dock's switch).
    pub fn set_glass_bend(&mut self, amount: f32) {
        self.piece_amt = Some(amount.clamp(0.0, 1.0));
    }
}

/// The live layer over a piece of glass, its shape and the picture it shows, and the glass's thin bright rim (a
/// stroke round the same shape) with its shape.
/// (p593: also the rim's shape and the outline it was last given, so it gets Apple's smooth corners only when it changes)
type CapLayer = (
    SpriteVisual,
    RClip,
    CompositionSurfaceBrush,
    ShapeVisual,
    CompositionRoundedRectangleGeometry,
    CompositionSpriteShape,
    std::cell::Cell<[f32; 5]>,
);

fn build_cap(c: &Compositor, base: &SpriteVisual) -> Result<CapLayer> {
    let surface = crate::glasscap::source(c).ok_or_else(crate::glasscap::fail)?;
    let b = c.CreateSurfaceBrushWithSurface(&surface)?;
    b.SetStretch(CompositionStretch::None)?;
    b.SetHorizontalAlignmentRatio(0.0)?;
    b.SetVerticalAlignmentRatio(0.0)?;
    b.SetScale(v2(crate::glasscap::DOWN, crate::glasscap::DOWN))?;
    let v = c.CreateSpriteVisual()?;
    v.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
    let g = RClip::attach(c, &v)?;
    v.SetBrush(&b)?;
    v.SetIsVisible(false)?;
    let below: Visual = base.cast()?;
    base.Parent()?.Children()?.InsertAbove(&v, &below)?;
    // the thin bright rim of Liquid Glass: a hairline round the piece, lit from straight above as every other rim is: bright
    // along the top and, a little less, along the bottom, faint down the sides (`light_ends` says how it goes round the corners)
    let rg = c.CreateRoundedRectangleGeometry()?;
    let shape = c.CreateSpriteShapeWithGeometry(&rg)?;
    let grad = c.CreateLinearGradientBrush()?;
    grad.SetStartPoint(v2(0.0, 0.0))?;
    grad.SetEndPoint(v2(0.0, 1.0))?;
    for (k, a) in HAIRLINE {
        let o = if k < 0.0 { 1.0 + 0.2 * k } else { 0.2 * k };
        let stop =
            c.CreateColorGradientStopWithOffsetAndColor(o, windows::UI::Color { A: a, R: 255, G: 255, B: 255 })?;
        grad.ColorStops()?.Append(&stop)?;
    }
    shape.SetStrokeBrush(&grad)?;
    shape.SetStrokeThickness(1.0)?;
    let sv = c.CreateShapeVisual()?;
    sv.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
    sv.Shapes()?.Append(&shape)?;
    sv.SetIsVisible(false)?;
    let over: Visual = v.cast()?;
    base.Parent()?.Children()?.InsertAbove(&sv, &over)?;
    Ok((v, g, b, sv, rg, shape, std::cell::Cell::new([f32::NAN; 5])))
}

/// The hairline's light, from the top edge down and (below 0) from the bottom edge up: how far down the corner, in corner radii, and
/// how bright. p625: Apple's light, as every drawn rim's (`gfx::LIGHT_DOWN`), over the faint line that is all the way round
/// (p627: the foot as the top).
const HAIRLINE: [(f32, u8); 10] = [
    (0.0, 98),
    (0.034, 74),
    (0.134, 61),
    (0.5, 40),
    (1.0, 26),
    (-1.0, 26),
    (-0.5, 40),
    (-0.134, 61),
    (-0.034, 74),
    (-0.001, 98),
];

/// The hairline's light goes round the corners as the drawn rims' does, however tall the glass is.
fn light_ends(shape: &CompositionSpriteShape, h: f32, rad: f32) -> Result<()> {
    let e = (rad.max(3.0) / h.max(1.0)).clamp(0.002, 0.5);
    let stops = shape.StrokeBrush()?.cast::<CompositionLinearGradientBrush>()?.ColorStops()?;
    for (i, (k, _)) in HAIRLINE.iter().enumerate() {
        stops.GetAt(i as u32)?.SetOffset(if *k < 0.0 { 1.0 + e * k } else { e * k })?;
    }
    Ok(())
}

/// Where the live picture lies under a piece, and how much it is stretched. p604: the glass wave orb's ball (style 11) has a
/// full-size patch of its own in it, put with its middle on the ball's.
fn cap_look(b: &CompositionSurfaceBrush, r: Rect, style: u8, at: (f32, f32)) {
    let (scale, (x, y)) = match crate::glasscap::ball_mid() {
        Some((mx, my)) if style & 15 == 11 => (1.0, (r.cx().round() - mx, r.cy().round() - my)),
        _ => (crate::glasscap::DOWN, at),
    };
    let _ = b.SetScale(v2(scale, scale));
    let _ = b.SetOffset(v2(x, y));
}

/// Puts piece `idx`'s live layer on its shape (`op` 0 or `amt` 0: hidden), bent the way `style` says (0 the usual
/// way, 2 like Apple's Control Center buttons). Made the first time it is needed; only touched when the shape, the
/// opacity, the strength or the style changed (or the capture has to start again).
#[allow(clippy::too_many_arguments)]
/// p554: windows whose big glass has no bright rim (the launcher: Apple's search bar and results have none)
static NO_RIM: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn bend_piece(
    c: &Compositor,
    skins: &Skins,
    key: usize,
    idx: usize,
    g: &mut Glass,
    r: Rect,
    rad: f32,
    op: f32,
    amt: f32,
    style: u8,
    fade: Option<(f32, f32)>,
) {
    // (p623: a panel that only fades: how much of its own layer shows, and how much of it there is in the glass's picture, which is
    // made as it is at rest from the first frame on)
    let (seen, mix) = fade.unwrap_or((op, 1.0));
    // ("Liquid glass" off: only the desktop widgets keep their live glass; the rest is plain blur)
    let want = amt > 0.001 && op > 0.002 && r.w > 8.0 && r.h > 8.0 && crate::glasscap::glass_allowed(key);
    // (Windows' transparency off: a solid surface, nothing live over it; the orbs keep their balls)
    let want = want && (!solid() || matches!(style & 15, 3 | 11));
    if want && g.cap.is_none() && !BEND_FAILED.load(std::sync::atomic::Ordering::Relaxed) {
        match build_cap(c, &g.sprite) {
            Ok(l) => {
                if !BEND_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    crate::log!("glass bend: live layer ready (strength {:.2})", amt);
                }
                if let (Ok(v), Ok(sv)) = (l.0.cast::<Visual>(), l.3.cast::<Visual>()) {
                    skins.live.borrow_mut().extend([v, sv]);
                }
                g.cap = Some(l);
            }
            Err(e) => {
                crate::log!("glass bend: the live layer could not be made ({e}); the plain glass stays");
                BEND_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        g.rlast = [f32::NAN; 8];
    }
    if g.cap.is_none() {
        return;
    }
    // the capture stopped while this piece was out of sight: it starts again
    let restart = want && !crate::glasscap::running();
    // (the window may have moved since: the live picture is looked up where it is now)
    if want {
        if let (Some((_, _, b, _, _, _, _)), Some(at)) = (g.cap.as_ref(), crate::glasscap::offset(key)) {
            cap_look(b, r, style, at);
        }
    }
    let now = if want {
        let kind = f32::from(style) + if crate::menubar::thick_glass() { 0.5 } else { 0.0 };
        [r.x, r.y, r.w, r.h, rad, seen, amt, kind + mix * 0.25]
    } else {
        [-1.0; 8]
    };
    if now == g.rlast && !restart {
        return;
    }
    let was_on = g.rlast[0].is_finite() && g.rlast[0] != -1.0;
    let was = std::mem::replace(&mut g.rlast, now);
    let Some((v, geo, b, sv, rg, shape, shaped)) = g.cap.as_ref() else {
        return;
    };
    // p626: a panel that closes takes its glass with it, also glass that came late and is still coming in softly
    if was_on && (!want || seen < was[5]) && SOFT.with(|s| s.borrow_mut().remove(&(key, idx))) {
        let _ = v.StopAnimation(&HSTRING::from("Opacity"));
    }
    // p626: only fading, in its place, its glass long drawn: nothing of its picture changes, so the glass is not looked through again for
    // each step of the fade (for every piece of the panel, every time)
    if fade.is_some() && was_on && want && !restart && only_fades(&was, &now) && crate::glasscap::settled(key, idx) {
        let _ = v.SetOpacity(seen);
        let _ = sv.SetOpacity(seen);
        return;
    }
    if !want {
        let _ = v.SetIsVisible(false);
        let _ = sv.SetIsVisible(false);
        cap_unwait(key, idx);
        crate::glasscap::place(key, idx, None, 0, 0.0);
        return;
    }
    if !was_on || restart {
        if let Some(s) = crate::glasscap::source(c) {
            let _ = b.SetSurface(&s);
        }
    }
    if let Some(at) = crate::glasscap::offset(key) {
        cap_look(b, r, style, at);
    }
    let _ = geo.SetOffset(v2(r.x, r.y));
    let _ = geo.SetSize(v2(r.w, r.h));
    let _ = geo.SetCornerRadius(v2(rad, rad));
    let _ = rg.SetOffset(v2(r.x + 0.5, r.y + 0.5));
    let _ = rg.SetSize(v2((r.w - 1.0).max(1.0), (r.h - 1.0).max(1.0)));
    let _ = rg.SetCornerRadius(v2((rad - 0.5).max(0.0), (rad - 0.5).max(0.0)));
    // p593: the hairline follows the glass's smooth corners (Windows' own rounded shape stays as the fallback; a capsule
    // or a circle is the same either way)
    let outline = [r.x, r.y, r.w, r.h, rad];
    if outline != shaped.get() {
        let was = shaped.get();
        // (NaN the first time: not equal)
        if (was[3], was[4]) != (r.h, rad) {
            let _ = light_ends(shape, r.h, rad);
        }
        shaped.set(outline);
        let inner = Rect::new(r.x + 0.5, r.y + 0.5, (r.w - 1.0).max(1.0), (r.h - 1.0).max(1.0));
        let ir = (rad - 0.5).max(0.0);
        let capsule = ir >= inner.w.min(inner.h) * 0.5 - 0.25 || ir < 0.5;
        match if capsule { None } else { smooth_geo::rounded(c, inner, ir) } {
            Some(pg) => {
                let _ = shape.SetGeometry(&pg);
            }
            None => {
                let _ = shape.SetGeometry(rg);
            }
        }
    }
    let _ = v.SetOpacity(seen);
    let _ = sv.SetOpacity(seen);
    match GROWN.with(|g| g.get()).filter(|g| g.0 == key && g.1 == idx) {
        Some((_, _, f, frad)) => {
            // (p624: in front of the blur behind the Control Center, only as far as it has grown)
            // (p627: and the launcher's lens is worked out for the shape it has now)
            let real = fade.is_some() || style & 15 == crate::glasscap::LENS;
            let cut = if real { [r.x, r.y, r.w, r.h, rad] } else { [0.0; 5] };
            crate::glasscap::place_mixed(key, idx, Some([f.x, f.y, f.w, f.h, frad, amt]), style, 1.0, mix, cut);
        }
        None if fade.is_some() => {
            crate::glasscap::place_mixed(key, idx, Some([r.x, r.y, r.w, r.h, rad, amt]), style, 1.0, mix, [0.0; 5]);
        }
        None => crate::glasscap::place(key, idx, Some([r.x, r.y, r.w, r.h, rad, amt]), style, op),
    }
    // (the gaps' blur has no bright rim: only the buttons have one)
    // (p604: nor the glass wave orb's ball: it draws its own edge)
    // (p607: nor the glass whose rim the app draws itself: this second line lay beside it, never quite on it, so the rim
    // came out thick along the top and with a gap between its dark and its light line)
    let rim_on = !matches!(style & 15, 10 | 11)
        && !(matches!(style & 15, 8 | 9) && crate::menubar::thick_glass())
        && !(matches!(style & 15, 0 | 2 | 4 | 5 | 7 | crate::glasscap::LENS)
            && NO_RIM.lock().unwrap_or_else(|p| p.into_inner()).contains(&key));
    if !rim_on {
        let _ = sv.SetIsVisible(false);
    }
    // p552: shown once its glass is drawn (until then the window's own blur under it shows, never an empty layer)
    if crate::glasscap::shown(key, idx) {
        let _ = v.SetIsVisible(true);
        if rim_on {
            let _ = sv.SetIsVisible(true);
        }
        cap_unwait(key, idx);
    } else {
        let _ = v.SetIsVisible(false);
        let _ = sv.SetIsVisible(false);
        cap_wait(key, idx, v, rim_on.then_some(sv));
    }
}

thread_local! {
    /// p626: glass that came late and was let in softly (window, piece): its own fade may still be on.
    static SOFT: std::cell::RefCell<std::collections::HashSet<(usize, usize)>> = std::cell::RefCell::default();
}

#[test]
fn a_piece_that_only_fades_is_not_worked_out_again() {
    let was = [10.0, 20.0, 170.0, 78.0, 39.0, 0.4, 1.0, 8.25];
    let with = |i: usize, v: f32| std::array::from_fn(|k| if k == i { v } else { was[k] });
    assert!(only_fades(&was, &with(5, 0.7)));
    assert!((0..8).filter(|i| *i != 5).all(|i| !only_fades(&was, &with(i, was[i] + 0.5))));
    // (one that is to be put afresh)
    assert!(!only_fades(&with(6, f32::NAN), &was));
}

/// p626: whether a piece is as it was the last time but for how much of it shows (see `bend_piece`).
fn only_fades(was: &[f32; 8], now: &[f32; 8]) -> bool {
    was.iter().zip(now).enumerate().all(|(i, (a, b))| i == 5 || a == b)
}

/// p623: whether all of `r` lies in the rounded shape `s` (its corner radius `rad`).
fn lies_in(r: Rect, s: Rect, rad: f32) -> bool {
    let rad = rad.min(s.w.min(s.h) * 0.5).max(0.0);
    [(r.x, r.y), (r.right(), r.y), (r.x, r.bottom()), (r.right(), r.bottom())].iter().all(|(x, y)| {
        let dx = (s.x + rad - x).max(x - s.right() + rad).max(0.0);
        let dy = (s.y + rad - y).max(y - s.bottom() + rad).max(0.0);
        dx * dx + dy * dy <= rad * rad + 0.5
    })
}

/// How much a piece of glass of this style bends, `amt` being the edge-bend setting.
fn bend_of(style: u8, amt: f32) -> f32 {
    // (a light-glass piece shows its own blur even with the edge bend off)
    let amt = if style & 0x80 != 0 { amt.max(0.002) } else { amt };
    match style & 15 {
        // the Siri orb is a glass ball whatever the edge-bend slider says
        3 | 11 => amt.max(0.6),
        // the launcher's own blur shows even with the edge bend off (it then bends nothing)
        4 | 7 | 8 | crate::glasscap::LENS => amt.max(0.002),
        // the launcher's buttons are lenses: they always bend a little
        6 => amt.max(0.45),
        // p552: the gaps' blur: blurred, never bent
        10 => 0.002,
        _ => amt,
    }
}

thread_local! {
    /// p607: the piece of glass (window, piece) that is growing, and the place and corner radius it grows to.
    static GROWN: std::cell::Cell<Option<(usize, usize, Rect, f32)>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// p559: the window whose plain blur is hidden while its panel waits for its live glass (0: none)
    static BASE_HOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// p552: live layers waiting until their glass is drawn: (window, piece, layer, its rim, since when)
    static CAP_WAIT: std::cell::RefCell<Vec<(usize, usize, SpriteVisual, Option<ShapeVisual>, std::time::Instant)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static CAP_TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// p552: how many pieces of glass have been made (a new one lies at the bottom: the gaps' blur goes under it again)
    static GLASS_MADE: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// p552: a live layer waits (hidden) until its glass is drawn; looked at every 16 ms while any waits.
fn cap_wait(key: usize, idx: usize, v: &SpriteVisual, sv: Option<&ShapeVisual>) {
    CAP_WAIT.with(|w| {
        let mut w = w.borrow_mut();
        match w.iter_mut().find(|e| e.0 == key && e.1 == idx) {
            Some(e) => e.3 = sv.cloned(),
            None => w.push((key, idx, v.clone(), sv.cloned(), std::time::Instant::now())),
        }
    });
    if CAP_TIMER.with(|c| c.get()) == 0 {
        let id = unsafe { windows::Win32::UI::WindowsAndMessaging::SetTimer(None, 0, 16, Some(cap_tick)) };
        CAP_TIMER.with(|c| c.set(id));
    }
}

fn cap_unwait(key: usize, idx: usize) {
    CAP_WAIT.with(|w| w.borrow_mut().retain(|e| !(e.0 == key && e.1 == idx)));
}

unsafe extern "system" fn cap_tick(_h: HWND, _m: u32, _id: usize, _t: u32) {
    cap_check();
}

/// p624: glass this late (thousandths of a second) finds its window on the screen already.
const LATE_MS: u128 = 250;

/// p624: this layer's opacity, up from nothing to what it is now, in a sixth of a second.
fn come_softly(v: &SpriteVisual) -> Result<()> {
    let (c, to) = (v.Compositor()?, v.Opacity()?);
    let a = c.CreateScalarKeyFrameAnimation()?;
    let ease = c.CreateCubicBezierEasingFunction(v2(0.33, 0.0), v2(0.3, 1.0))?;
    a.InsertKeyFrame(0.0, 0.0)?;
    a.InsertKeyFrameWithEasingFunction(1.0, to, &ease)?;
    a.SetDuration(windows::Foundation::TimeSpan { Duration: 1_600_000 })?;
    v.StartAnimation(&HSTRING::from("Opacity"), &a)
}

/// p562: looked at every frame as well as by the timer (Windows holds timers back while the app is busy with an
/// animation): the live layers that were waiting and are drawn now show at once.
unsafe fn cap_check() {
    let left = CAP_WAIT.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|(key, idx, v, sv, t0)| {
            // (drawn, or it has waited long enough: shown either way)
            let ready = crate::glasscap::shown(*key, *idx) || t0.elapsed().as_millis() > 1200;
            if ready {
                let _ = v.SetIsVisible(true);
                // (p624: glass that kept its window waiting comes in softly, never all at once)
                if t0.elapsed().as_millis() > LATE_MS && come_softly(v).is_ok() {
                    SOFT.with(|s| s.borrow_mut().insert((*key, *idx)));
                }
                if let Some(s) = sv {
                    let _ = s.SetIsVisible(true);
                }
            }
            !ready
        });
        w.len()
    });
    if left == 0 {
        let id = CAP_TIMER.with(|c| c.replace(0));
        if id != 0 {
            let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(None, id);
        }
    }
}

/// p552: put a piece of glass (its blur, its live layer and its rim) under all the others of its window.
fn lower_glass(root: &ContainerVisual, g: &Glass) -> Result<()> {
    let kids = root.Children()?;
    let base: Visual = g.sprite.cast()?;
    if let Some((v, _, _, sv, _, _, _)) = g.cap.as_ref() {
        kids.Remove(sv)?;
        kids.Remove(v)?;
    }
    kids.Remove(&base)?;
    kids.InsertAtBottom(&base)?;
    if let Some((v, _, _, sv, _, _, _)) = g.cap.as_ref() {
        kids.InsertAbove(v, &base)?;
        let over: Visual = v.cast()?;
        kids.InsertAbove(sv, &over)?;
    }
    Ok(())
}
