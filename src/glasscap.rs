//! The live picture behind the glass, bent at the glass's rim: Windows' screen capture (the one screen recorders
//! use) of the main screen, without Notch-Land's own windows in it, all on the graphics card.
//!
//! How it stays smooth and light:
//! - Windows hands over a frame only when the screen changed; it is handled at once on Windows' own capture thread
//!   (no timer, nothing waits for the app's drawing), so a video behind the glass lags it by as little as it can.
//! - Only the area under each piece of glass is used, at a third of the screen's size, lightly blurred.
//! - The bend works like Apple's Liquid Glass: in a thin band at the rim the glass's rounded edge shows what lies
//!   just past it, squeezed tighter toward the very edge, with a faint rainbow where the colours split. It is one
//!   smooth displacement (no steps or lines), made once per shape, and fades into Windows' own blur toward the
//!   middle, which stays calm like Apple's.
//! - The capture runs only while bent glass is on screen and stops a second after the last piece goes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{IInspectable, Interface, Result, BOOL};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_PRESENT_DO_NOT_WAIT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetWindowDisplayAffinity, GetWindowRect, IsWindowVisible, KillTimer, SetTimer,
    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};
use windows::UI::Composition::{Compositor, ICompositionSurface};
use windows_numerics::Vector2;

/// The picture is this many times smaller than the screen (each way).
pub const DOWN: f32 = 2.0;
/// The light blur on the picture (in its small pixels), so it matches the soft glass and shows no stair-steps.
// (3.6 screen pixels, whatever the resolution)
const BLUR: f32 = 3.6 / DOWN;
/// The Siri orb is Apple's clear glass: hardly blurred at all, only bent (in the picture's small pixels).
/// p598: used again: about one screen pixel, the lightest blur there is (about 5% of the strongest)
const ORB_BLUR: f32 = 0.6;
/// The band at the rim that bends is at most this share of the piece's shorter side (its width is a setting).
const BAND_SHARE: f32 = 0.5;
/// Inside the glass the band is half as wide again (at most this share of the shorter side), so what moves toward
/// the edge has room to stretch out before it is gone.
const STRETCH_SHARE: f32 = 0.5;
/// How much farther blue reaches than red (green halfway), for the faint rainbow at the rim.
#[allow(dead_code)]
const SPLIT: f32 = 0.06;
/// How much stronger the rim bends than the settings' strength alone gives (the picture behind the glass is pulled
/// harder toward the edge).
const WARP_GAIN: f32 = 1.6;
/// How far the rim also turns the picture, as a share of the bend: along the top and the bottom the right half
/// turns to the right and the left half to the left, and down the sides the lower half turns down and the upper half
/// up; on every edge the turn thins out to nothing at its middle.
const WARP_SHEAR: f32 = 0.55;
/// How long the capture keeps running after the last bent glass went away (seconds).
const IDLE_S: f32 = 1.0;
/// How often the app checks whether the capture is still wanted (ms; a light check, not a frame).
const CHECK_MS: u32 = 250;

/// A bent piece of glass: its window, its shape in the window (x, y, w, h, corner radius; px) and strength.
struct Piece {
    hwnd: isize,
    shape: [f32; 6],
    /// How it bends: 0 the usual way (the "Apple's way" setting decides which), 2 like Apple's Control Center
    /// buttons (the top to the right, the bottom to the left, the sides inward).
    style: u8,
    maps: Option<Maps>,
    /// How far in it is (0 - 1): the refraction grows in with it (materialize).
    op: f32,
    /// p623: how much of it is mixed into the glass's one picture (1: all of it; see `place_mixed`).
    mix: f32,
    /// p624: only this much of it is in the picture (x, y, w, h, corner radius; pixels in the window): a page growing out of its
    /// button (all of it: a width of 0).
    cut: [f32; 5],
    /// p558: which time it was put where it is (a new number each time it comes again or jumps to another place)
    gen: u32,
}

/// Made once for a shape (in small pixels): the picture under it with a margin, where each pixel takes its colour
/// from, and how much of the bent picture shows.
/// p607: the next number for a shape (0: none).
static NEXT_MAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// p635: a menu's wide blur: the small picture of what is behind it, the same blurred, and the blur between them.
struct Veil {
    small: ID2D1Bitmap1,
    soft: ID2D1Bitmap1,
    img: ID2D1Image,
    blur: ID2D1Effect,
}

struct Maps {
    /// p607: its own number, never used twice (its picture's address can come again once it is let go)
    id: usize,
    key: [i32; 6],
    /// When it was made (a resizing piece keeps its shape for a moment before it is made again).
    made: Instant,
    size: (f32, f32),
    crop: ID2D1Bitmap1,
    crop_img: ID2D1Image,
    /// p604: how many times smaller than the screen it is (`DOWN`; 1 for the glass wave orb's ball)
    down: f32,
    /// How much the picture under it is blurred (its small pixels).
    blur: f32,
    /// How much richer its colours are made after the blur (1.3; 1.8 with the light blur).
    sat: f32,
    /// p613: the one-pass shader's map: where each pixel looks and how much of the glass shows, in one (8 bytes a pixel); or, for
    /// Direct2D's own effects, the two apart. Only the ones the way in use needs are made.
    map: Option<ID2D1Image>,
    apart: Option<(ID2D1Image, ID2D1Image)>,
    /// How much of the strong blur shows, top to bottom (none: the piece does not fade, all of it shows).
    grad: Option<ID2D1Image>,
    /// p633: its map shades instead of bending (the blur behind a whole panel, see `back_fade`)
    shade: bool,
    /// p615: how much of the middle's stronger blur shows (made the first time there is text behind the piece), and how wide the
    /// edge is in which the glass bends (small pixels).
    mid: RefCell<Option<ID2D1Image>>,
    /// p635: what its wide veil is made with (a menu, see `veil`).
    veil: RefCell<Option<Veil>>,
    /// p627: only the room for the picture under a piece of lens glass (see `LENS`): all else is worked out as it is drawn
    lens: bool,
    band: f32,
    /// p613: the part of the picture where any glass shows (whole small pixels: left, top, right, bottom); the room round it is
    /// only there for the blur to look into, and is no longer drawn.
    inner: [f32; 4],
    scale: f32,
    /// How strong its rainbow is (1 = the settings'; the clear look's is fainter).
    rainbow: f32,
    /// p569: a widget's glass shows only the desktop: where its picture of the screen was last taken (full pixels; it
    /// is kept while a window lies over the widget)
    wall_at: Cell<[f32; 4]>,
    /// p601: how much it is drawn stretched (1 = as made; the Control Center zooming as it opens and closes), and the
    /// last size it was asked for with when that came (the exact shape is made once that has held still)
    zoom: Cell<(f32, f32)>,
    seen: Cell<([i32; 6], Instant)>,
}

/// p601: a piece of the Control Center's or the widgets' glass that is only scaled (it zooms as it opens and closes): how much
/// its shape is drawn stretched, until its size has held still for a moment. Making the shape again costs the glass 70 - 110 ms
/// for a whole panel, and it was made again and again while the panel zoomed, so the glass fell behind.
fn zoom_of(m: &Maps, key: &[i32; 6], shape: &[f32; 6], style: u8) -> Option<(f32, f32)> {
    if m.key == *key || m.key[3..] != key[3..] || !matches!(style & 15, 8 | 9 | 10) {
        return None;
    }
    let (w0, h0) = (m.key[0].max(1) as f32, m.key[1].max(1) as f32);
    let (zx, zy) = (shape[2] / DOWN / w0, shape[3] / DOWN / h0);
    // (the same shape, larger or smaller: its sides and its corners all scaled alike)
    let even = (zx - zy).abs() < 0.03 + 2.0 / w0.min(h0);
    let round = m.key[2] < 3 || (key[2] as f32 / m.key[2] as f32 - zx).abs() < 0.1 + 1.5 / m.key[2] as f32;
    if !even || !round || !(0.8..1.25).contains(&zx) || !(0.8..1.25).contains(&zy) {
        return None;
    }
    let (k, t) = m.seen.get();
    if k != *key {
        m.seen.set((*key, Instant::now()));
        return Some((zx, zy));
    }
    (t.elapsed() < std::time::Duration::from_millis(90)).then_some((zx, zy))
}

struct Gpu {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    swapchain: IDXGISwapChain1,
    dc: ID2D1DeviceContext,
    blur: ID2D1Effect,
    /// The saturation boost after the blur (set for each piece).
    sat: ID2D1Effect,
    /// The results' blur fading down: a light blur of the same picture, and the strong blur faded by a top-to-bottom
    /// mask before it is laid over the light one (a piece that does not fade has a full mask: only the strong one).
    blur_light: ID2D1Effect,
    blur_fade: ID2D1Effect,
    /// One displacement per colour (red, green, blue), each reaching a little farther: the rainbow at the rim.
    bends: [ID2D1Effect; 3],
    fade: ID2D1Effect,
    /// Lighter mode's way through: the bent picture (all three bends, or the first alone) into the frost, and which way is set
    /// up now.
    frosted: ID2D1Effect,
    sum_img: ID2D1Image,
    bend0_img: ID2D1Image,
    lite: Cell<bool>,
    /// The frost where the screen behind has detail: the sharp picture against the blurred one (both ways).
    hp_a: ID2D1Effect,
    hp_b: ID2D1Effect,
    out: ID2D1Image,
    /// The one-pass shader and its picture (None when this PC cannot make it: Direct2D's own effects are used).
    one: Option<(ID2D1Effect, ID2D1Image)>,
    /// p627: the launcher's lens glass (None when this PC cannot make it)
    lens: Option<LensFx>,
    /// p613: the strong blur alone (glass that does not fade shows nothing of the light one: it is not made then), the two laid
    /// together, and which of them the rest is set up for now.
    blur_img: ID2D1Image,
    mixed_img: ID2D1Image,
    fades: Cell<bool>,
    /// p613: what the effects were last told for a piece, so they are only told again what is new.
    told: Cell<Option<([f32; 19], [u32; 6])>>,
    /// p560: the frost, an empty picture in its place for glass without it, and which of the two is set now.
    frost_img: ID2D1Image,
    no_frost: ID2D1Image,
    frost_in: Cell<(bool, bool)>,
    /// p615: glass with text behind it: its picture blurred a little more, in its colours, cut to the piece's middle and laid
    /// over the bent one (it goes in with the frost, which lies over it; nothing of it is worked out for other glass).
    mid: Middle,
    /// The frosted picture and the same with its bright light rolled off (Direct2D's own effects), and which is set now.
    origin: (i32, i32),
    /// The live picture's buffer as Direct2D draws into it (made once: buffer 0 is always the one to draw into).
    target: ID2D1Bitmap1,
    /// The frame's picture as Direct2D reads it, with the buffer it wraps: Windows keeps handing over the same
    /// buffer (the pool holds one), so it is made once instead of every frame.
    shot: RefCell<Option<(usize, ID2D1Bitmap1)>>,
    /// p618: when that picture was taken, and the one before it (Windows' clock).
    shot_at: Cell<(i64, i64)>,
    /// The piece the effects were last set up for (its maps), so one piece on screen is not set up every frame.
    last: Cell<usize>,
    /// p607: a panel is open: Windows has two pictures of the screen to paint into, and the newest one is kept back until
    /// the next has come (with one, glass that moved could read it while Windows was painting the next picture into it, and
    /// showed a half-painted screen for a moment). `spare` is the other picture as Direct2D reads it.
    two: Cell<bool>,
    held: RefCell<Option<Direct3D11CaptureFrame>>,
    spare: RefCell<Option<(usize, ID2D1Bitmap1)>>,
    /// p614: what is behind the pieces that are looked at for text, as the processor reads it (only while such glass shows).
    read: RefCell<Option<ID2D1Bitmap1>>,
}

/// p615: the effects for the middle of a piece with text behind it (see `Gpu::mid`).
struct Middle {
    blur: ID2D1Effect,
    sat: ID2D1Effect,
    cut: ID2D1Effect,
    over: ID2D1Effect,
    img: ID2D1Image,
}

impl Middle {
    fn new(dc: &ID2D1DeviceContext) -> Result<Self> {
        unsafe {
            let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            set_f32(&blur, 0, BLUR)?;
            set_enum(&blur, 1, 0)?;
            set_enum(&blur, 2, 1)?;
            // (the same colours as the glass round it)
            let sat = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
            set_enum(&sat, 1, 2)?;
            sat.SetValue(2, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
            sat.SetInput(0, &output(&blur)?, true);
            let cut = dc.CreateEffect(&CLSID_D2D1AlphaMask)?;
            cut.SetInput(0, &output(&sat)?, true);
            let over = dc.CreateEffect(&CLSID_D2D1Composite)?;
            over.SetInputCount(2)?;
            over.SetInput(0, &output(&cut)?, true);
            let img = output(&over)?;
            Ok(Middle { blur, sat, cut, over, img })
        }
    }
}

/// p615: how much of the middle's stronger blur shows in a piece of this shape (as `Maps::key`), for a picture of `cw` x `ch`:
/// none in the edge that bends, all of it further in, softly from one to the other.
fn mid_mask(key: &[i32; 6], cw: u32, ch: u32, band: f32) -> Vec<u8> {
    let (w, h) = (key[0].max(1) as f32, key[1].max(1) as f32);
    let rad = (key[2].max(0) as f32).min(w.min(h) * 0.5);
    let (hx, hy) = (w * 0.5, h * 0.5);
    let (cp, cn) = crate::gfx::smooth_corner_shape(rad, hx.min(hy), crate::gfx::SMOOTHING);
    // (the room round the piece, the same on all sides, in whole pixels: as `map_data` lays it out)
    let (mx, my) = (((cw as f32 - w) * 0.5).round(), ((ch as f32 - h) * 0.5).round());
    let mut v = Vec::with_capacity((cw * ch * 4) as usize);
    for j in 0..ch {
        let py = j as f32 + 0.5 - my - hy;
        for i in 0..cw {
            let px = i as f32 + 0.5 - mx - hx;
            let d = -crate::gfx::smooth_rr_dist(px, py, hx, hy, cp, cn).0;
            let t = ((d / band.max(1.0) - WORDS_FROM) / (WORDS_FULL - WORDS_FROM)).clamp(0.0, 1.0);
            v.extend_from_slice(&[(t * t * (3.0 - 2.0 * t) * 255.0 + 0.5) as u8; 4]);
        }
    }
    v
}

impl Maps {
    /// p615: the piece's middle as a picture on the graphics card, made the first time it is asked for.
    fn middle(&self, dc: &ID2D1DeviceContext) -> Option<ID2D1Image> {
        let mut kept = self.mid.borrow_mut();
        if kept.is_none() {
            let (cw, ch) = (self.size.0 as u32, self.size.1 as u32);
            let px = mid_mask(&self.key, cw, ch, self.band);
            let plain = props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE);
            let size = D2D_SIZE_U { width: cw, height: ch };
            *kept = unsafe { dc.CreateBitmap(size, Some(px.as_ptr() as *const _), cw * 4, &plain) }
                .ok()
                .and_then(|b| b.cast().ok());
        }
        kept.clone()
    }
}

impl Gpu {
    /// The frame's picture becomes the one the glass is drawn from.
    fn take_shot(&self, frame: &Direct3D11CaptureFrame) -> Result<()> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let shot = unsafe { access.GetInterface::<IDXGISurface>() }?;
        let id = shot.as_raw() as usize;
        let when = frame.SystemRelativeTime().map_or(i64::MAX, |t| t.Duration);
        let mut kept = self.shot.borrow_mut();
        if kept.as_ref().is_some_and(|k| k.0 == id) {
            self.shot_at.set((when, self.shot_at.get().1));
            return Ok(());
        }
        let mut spare = self.spare.borrow_mut();
        if !spare.as_ref().is_some_and(|k| k.0 == id) {
            let p = props(D2D1_ALPHA_MODE_IGNORE, D2D1_BITMAP_OPTIONS_NONE);
            let b = unsafe { self.dc.CreateBitmapFromDxgiSurface(&shot, Some(&p)) }?;
            *spare = Some((id, b));
        }
        std::mem::swap(&mut *kept, &mut *spare);
        self.shot_at.set((when, self.shot_at.get().0));
        if !self.two.get() {
            *spare = None;
        }
        Ok(())
    }

    /// Done with a frame: it goes back to Windows, or (a panel is open) it is kept and the one before it goes back.
    fn done_with(&self, frame: Direct3D11CaptureFrame) {
        let back = if self.two.get() { self.held.replace(Some(frame)) } else { Some(frame) };
        if let Some(f) = back {
            let _ = f.Close();
        }
    }

    /// A panel opened or closed: two pictures to paint into, or one (no more memory than needed while nothing is open).
    /// The picture in use stays as it is until the next one comes.
    fn fit_buffers(&self) {
        let want = PANEL_OPEN.load(std::sync::atomic::Ordering::Relaxed) && !see_through_on();
        if want == self.two.get() {
            return;
        }
        if let Some(f) = self.held.take() {
            let _ = f.Close();
        }
        let made = (|| -> Result<()> {
            let dxgi: IDXGIDevice = unsafe { self.swapchain.GetDevice()? };
            let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
            let n = if want { 2 } else { 1 };
            self.pool.Recreate(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, n, self._item.Size()?)
        })();
        *self.spare.borrow_mut() = None;
        match made {
            Ok(()) => self.two.set(want),
            // (it stays with one, as before; not asked again until the next panel)
            Err(e) => {
                diag(format_args!("the pictures of the screen could not be changed: {e}"));
                PANEL_OPEN.store(self.two.get(), std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    gpu: Option<Gpu>,
    pieces: HashMap<(usize, usize), Piece>,
}

// The graphics objects are only used while the lock is held, on a device and a Direct2D factory made for use from
// more than one thread.
unsafe impl Send for Shared {}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let mut g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(Shared::default);
    apply_pending(s);
    f(s)
}

thread_local! {
    static SURFACE: RefCell<Option<ICompositionSurface>> = const { RefCell::new(None) };
    static TIMER: Cell<usize> = const { Cell::new(0) };
    static UNUSED: Cell<Option<Instant>> = const { Cell::new(None) };
    static FAILED: Cell<bool> = const { Cell::new(false) };
    static ORIGIN: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static DISPLAY_TIMER: Cell<usize> = const { Cell::new(0) };
    /// Each window with glass (by its root visual): its window.
    static ROOTS: RefCell<HashMap<usize, isize>> = RefCell::new(HashMap::new());
    /// The windows already left out of screen captures.
    static HIDDEN: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

/// Which way the rim bends: true = it shows what lies just past the edge, squeezed in (Apple's way); false = it
/// shows what is inside the glass, stretched out toward the edge (the "Glass edge: Apple's way" setting).
static OUTWARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The launcher's own blur (the "Launcher blur" setting, 0 - 1; 0 = Windows' blur): the live picture then covers
/// the whole of the launcher's glass, blurred this much by Notch-Land, so the rest of the system keeps its own blur.
static LAUNCHER_BLUR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The window whose glass is looked at for how bright the screen behind it is (its biggest piece), and the answer:
/// 0 black to 1 white, below 0 while nothing has been looked at yet.
static PROBE_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static LUMA: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xBF80_0000); // -1

/// Look at how bright the screen is behind this window's glass (the launcher asks for its results and card).
pub fn set_probe(hwnd: isize) {
    if PROBE_HWND.swap(hwnd, std::sync::atomic::Ordering::Relaxed) != hwnd {
        LUMA.store(0xBF80_0000, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How bright the screen is behind the looked-at glass (0 black - 1 white), once it has been looked at.
pub fn behind_luma() -> Option<f32> {
    let v = f32::from_bits(LUMA.load(std::sync::atomic::Ordering::Relaxed));
    (v >= 0.0).then_some(v)
}

/// p609: what a window's glass has behind it: whether that is light (its words are dark then), since when, and how far the
/// words were on their way when it last changed. Apple's glass does the same: over something light it stays light and its
/// words turn dark, over something dark the other way round.
struct Ink {
    hwnd: isize,
    /// One button of the Control Center or one widget of the menu bar (which piece of glass), with a colour of its own for its
    /// words (p622: again); `None`: the window, with the look of the words that are on no button.
    piece: Option<usize>,
    /// Where that button is in its window (pixels: left, top, width, height).
    at: [f32; 4],
    /// How bright it is behind it (0 - 1), as last looked at.
    luma: f32,
    /// Something light is behind it: its words are dark then (p625: or, with the grey tint on, the glass is grey).
    light: Turn,
    /// p625: something very dark is behind it: a dark line would not show there, so its rim has a light one (see `gfx::set_deep`).
    deep: Turn,
    /// p627: the colours behind it: all over, by its left side and by its right one (0 - 1): its rims take a little of them.
    over: [[f32; 3]; 3],
    /// p629: how much of the grey tint its glass has (see `grey_in`).
    grey: f32,
    /// They changed so much that its window has to be told.
    recolour: bool,
    /// Something changed behind it since it was looked at.
    stale: bool,
    /// Its glass showed the last time the glass was drawn (new glass takes its look at once, with no fade).
    shown: bool,
}
static INKS: Mutex<Vec<Ink>> = Mutex::new(Vec::new());

/// p625: something that is so or is not, and takes a moment (`INK_TIME`) from one to the other.
#[derive(Clone, Copy, Default)]
struct Turn {
    on: bool,
    from: f32,
    since: Option<Instant>,
}

impl Turn {
    fn now(&self) -> f32 {
        let to = f32::from(u8::from(self.on));
        let Some(t) = self.since else { return to };
        let t = (t.elapsed().as_secs_f32() / INK_TIME).min(1.0);
        self.from + (to - self.from) * t * t * (3.0 - 2.0 * t)
    }

    /// `on` from now on, with no fade when `at_once` (its window is told if it was not so, or if it is to be `told` anyway).
    fn to(&mut self, on: bool, at_once: bool, told: bool) {
        let was = self.on;
        if on != was {
            (self.from, self.on, self.since) = (self.now(), on, Some(Instant::now()));
        }
        if at_once {
            (self.from, self.since) = (f32::from(u8::from(on)), (on != was || told).then(Instant::now));
        }
    }
}

/// Dark words from this brightness up, white ones again below the other (between the two it stays as it is, so it never
/// flickers back and forth), and how long the change takes (seconds).
/// (p610: 0.55 and 0.47 before, when the glass still darkened what was behind it. White and black words are equally easy to read
/// at 0.46: turned here, either keeps about 4 to 1 or more on plain glass.)
const INK_ON: f32 = 0.50;
const INK_OFF: f32 = 0.43;
const INK_TIME: f32 = 0.30;
/// p625: "something very dark" (a black or dark grey window) from this brightness down, no longer above the other.
const DEEP_ON: f32 = 0.20;
const DEEP_OFF: f32 = 0.26;
/// Told to a window whose words change with what is behind its glass: draw again.
pub const WM_INK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x3E9;

/// p614: how much more a button of the Control Center or a widget of the menu bar blurs while there is text behind it (its
/// neighbour, with none behind it, stays as clear as it was), and how long the change takes (seconds).
/// p615: only a little more, just so its own words are easy to read (1.7 before), and only in its middle, where they are: the
/// edge, where the glass bends, keeps its blur, so all of the bend is still seen.
const WORDS_BLUR: f32 = 1.4;
/// p615: where that middle starts and where all of it is reached, from the edge in (1 = where the bend has ended).
const WORDS_FROM: f32 = 0.55;
const WORDS_FULL: f32 = 1.2;
const WORDS_TIME: f32 = 0.28;
/// Text from this share of the piece up, none any more below the other (see `words::share`).
const WORDS_ON: f32 = 0.05;
const WORDS_OFF: f32 = 0.025;
/// The pieces are looked at again no sooner than this after the last time (milliseconds), and only if something changed behind
/// them.
const WORDS_AGAIN: u128 = 300;

/// Whether there is text behind a piece, and since when.
struct Words {
    pk: (usize, usize),
    over: bool,
    from: f32,
    since: Option<Instant>,
    /// Something changed behind it since it was looked at.
    stale: bool,
    /// It was looked at (a new piece takes its look at once, with no fade).
    known: bool,
    /// p624: looked at for the first time just now, and there is text.
    new: bool,
}
static WORDS: Mutex<(Option<Instant>, Vec<Words>)> = Mutex::new((None, Vec::new()));
/// The window whose pieces do this, and how many of its pieces, from the first.
static WORDS_IN: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static WORDS_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// p614: the first `n` pieces of this window's glass blur more where there is text behind them.
pub fn blur_over_words(hwnd: isize, n: usize) {
    WORDS_IN.store(hwnd, std::sync::atomic::Ordering::Relaxed);
    WORDS_N.store(n, std::sync::atomic::Ordering::Relaxed);
}

impl Words {
    fn now(&self) -> f32 {
        let to = f32::from(u8::from(self.over));
        let Some(t) = self.since else { return to };
        let t = (t.elapsed().as_secs_f32() / WORDS_TIME).min(1.0);
        self.from + (to - self.from) * t * t * (3.0 - 2.0 * t)
    }

    /// It was looked at: this share of it is text.
    fn see(&mut self, share: f32) {
        let over = share >= if self.over { WORDS_OFF } else { WORDS_ON };
        self.new = !self.known && over;
        if over != self.over {
            // (a new piece: there at once, and drawn again with it)
            self.from = if self.known { self.now() } else { f32::from(u8::from(over)) };
            self.over = over;
            self.since = Some(Instant::now());
        }
        self.known = true;
    }
}

/// A button of the Control Center or a widget of the menu bar that shows (see `blur_over_words`).
fn has_words_of_its_own(p: &Piece, pk: (usize, usize)) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    p.style & 15 == 8 && p.hwnd == WORDS_IN.load(Relaxed) && pk.1 < WORDS_N.load(Relaxed) && p.op > 0.02
}

/// How much more this piece blurs now, for what is behind it.
fn words_blur(p: &Piece, pk: (usize, usize)) -> f32 {
    if !has_words_of_its_own(p, pk) {
        return 1.0;
    }
    let mut g = WORDS.lock().unwrap_or_else(|p| p.into_inner());
    match g.1.iter().find(|w| w.pk == pk) {
        Some(w) => 1.0 + (WORDS_BLUR - 1.0) * w.now(),
        None => {
            g.1.push(Words { pk, over: false, from: 0.0, since: None, stale: true, known: false, new: false });
            1.0
        }
    }
}

/// Which pieces are looked at for text now (`here`: the pieces that show, and whether what is behind them changed): a new one
/// at once, the others after a while and only if something changed.
fn words_due(here: impl Fn((usize, usize)) -> Option<bool>) -> Vec<(usize, usize)> {
    let mut g = WORDS.lock().unwrap_or_else(|p| p.into_inner());
    let (at, all) = &mut *g;
    all.retain_mut(|w| match here(w.pk) {
        Some(new) => {
            w.stale |= new;
            true
        }
        None => false,
    });
    let due = at.map_or(true, |a| a.elapsed().as_millis() >= WORDS_AGAIN);
    all.iter().filter(|w| w.stale && (due || !w.known)).map(|w| w.pk).collect()
}

/// p624: text was found just now behind glass that has just come (told once).
fn words_new() -> bool {
    let mut g = WORDS.lock().unwrap_or_else(|p| p.into_inner());
    g.1.iter_mut().fold(false, |any, w| std::mem::take(&mut w.new) | any)
}

/// Goes on for as long as a piece is on its way from one blur to the other, or has to be looked at again.
fn words_tell() {
    let mut g = WORDS.lock().unwrap_or_else(|p| p.into_inner());
    let mut more = false;
    for w in g.1.iter_mut() {
        if w.since.is_some() {
            // (drawn once more after the last step, so it ends exactly there)
            if w.since.is_some_and(|t| t.elapsed().as_secs_f32() >= WORDS_TIME) {
                w.since = None;
            }
            more = true;
        }
        more |= w.stale;
    }
    drop(g);
    if more {
        redo();
    }
}

impl Ink {
    fn see(&mut self, luma: f32) {
        // (new glass takes its look at once, and its window is told so; a button always: until now it went by the window, which
        // may be the other way round)
        let (new, told) = (self.luma < 0.0 || !self.shown, self.piece.is_some());
        self.light.to(luma >= if self.light.on { INK_OFF } else { INK_ON }, new, told);
        self.deep.to(luma <= if self.deep.on { DEEP_OFF } else { DEEP_ON }, new, told);
        self.luma = luma;
        self.stale = false;
    }
}

/// p609: how dark the words on this window's glass are now (0 white, 1 dark). Without the live clear glass always white: nothing
/// is known of the screen then.
pub fn ink(hwnd: isize) -> f32 {
    // (p624: always white with the grey tint; p635: and on the dock and the app switcher in dark mode)
    if greyed(hwnd) || (DARK.load(std::sync::atomic::Ordering::Relaxed) && dock_like(hwnd)) {
        return 0.0;
    }
    look(hwnd, None, |i| i.light.now()).unwrap_or(0.0)
}

/// p627: whether this window's grey tint has to be painted by the window itself: the live glass has it in its own picture, whatever is
/// behind it; without that (Windows' plain blur) nothing else would.
pub fn grey_painted(hwnd: isize) -> bool {
    greyed(hwnd) && !live()
}

/// p625: how much of the light line down the sides this window's glass has (see `gfx::set_deep`): 1 over something very dark, else 0.
/// (p627: none with the grey tint: over black the glass is grey, as Apple's, and ends where its grey does.)
pub fn deep(hwnd: isize) -> f32 {
    if greyed(hwnd) {
        return 0.0;
    }
    look(hwnd, None, |i| i.deep.now()).unwrap_or(0.0)
}

/// p625: the same for the one button or widget of the Control Center's window with (`x`, `y`) in it (see `ink_at`).
pub fn deep_at(x: f32, y: f32) -> f32 {
    let hwnd = WORDS_IN.load(std::sync::atomic::Ordering::Relaxed);
    if greyed(hwnd) {
        return 0.0;
    }
    look(hwnd, Some((x, y)), |i| i.deep.now()).unwrap_or(0.0)
}

/// p627: the colour of this window's glass, all over, by its left side and by its right one, for its rims (see `gfx::set_over`); none
/// while it is not known.
pub fn over(hwnd: isize) -> Option<[[f32; 3]; 3]> {
    over_of(hwnd, None)
}

/// p627: the same for the one button or widget of the Control Center's window with (`x`, `y`) in it (see `ink_at`).
pub fn over_at(x: f32, y: f32) -> Option<[[f32; 3]; 3]> {
    over_of(WORDS_IN.load(std::sync::atomic::Ordering::Relaxed), Some((x, y)))
}

fn over_of(hwnd: isize, at: Option<(f32, f32)>) -> Option<[[f32; 3]; 3]> {
    // (p634: its two sides as they are beside the glass: the dark line lies outside it)
    look(hwnd, at, |i| (i.luma >= 0.0).then(|| [crate::glassfx::seen(i.over[0], i.grey), i.over[1], i.over[2]]))
        .flatten()
}

/// Whether the screen behind the glass is known: the live clear glass is on.
fn live() -> bool {
    running() && CLEAR_BEND.load(std::sync::atomic::Ordering::Relaxed)
}

/// `of` what is behind this window's glass: behind the button with `at` in it, or, on none, behind them all.
fn look<T>(hwnd: isize, at: Option<(f32, f32)>, of: impl Fn(&Ink) -> T) -> Option<T> {
    if !live() {
        return None;
    }
    let g = INKS.lock().ok()?;
    let one = at.and_then(|(x, y)| nearest_ink(&g, hwnd, x, y));
    one.or_else(|| g.iter().find(|i| i.hwnd == hwnd && i.piece.is_none())).map(of)
}

/// p620: one look for all the buttons of the Control Center together: how bright it is behind them all, a big one counting for more
/// than a small one. (p622: only for the words that lie on none of the buttons; each button goes by itself again, see `ink_at`.)
fn together(all: &[Ink], hwnd: isize) -> Option<f32> {
    let mine = all.iter().filter(|i| i.hwnd == hwnd && i.piece.is_some() && i.shown && i.luma >= 0.0);
    let (sum, area) = mine.fold((0.0, 0.0), |(s, a), i| {
        let k = (i.at[2] * i.at[3]).max(1.0);
        (s + i.luma * k, a + k)
    });
    (area > 0.0).then(|| sum / area)
}

/// How dark the words of the Control Center's window that lie on no button are now (see `ink`).
pub fn words_ink() -> f32 {
    ink(WORDS_IN.load(std::sync::atomic::Ordering::Relaxed))
}

/// p622: how dark the words are on the one button or widget of the Control Center's window with (`x`, `y`) in it (pixels in the
/// window): white where it is dark behind that button, dark where it is light, whatever its neighbours have, as Apple's do.
pub fn ink_at(x: f32, y: f32) -> f32 {
    let hwnd = WORDS_IN.load(std::sync::atomic::Ordering::Relaxed);
    if greyed(hwnd) {
        return 0.0;
    }
    look(hwnd, Some((x, y)), |i| i.light.now()).unwrap_or(0.0)
}

/// The button that (`x`, `y`) is in (two lie over each other only while one grows, moves or a menu opens out of it: then the one
/// whose middle is nearest).
fn nearest_ink(all: &[Ink], hwnd: isize, x: f32, y: f32) -> Option<&Ink> {
    let off = |i: &Ink| (i.at[0] + i.at[2] * 0.5 - x).abs() + (i.at[1] + i.at[3] * 0.5 - y).abs();
    all.iter()
        .filter(|i| i.hwnd == hwnd && i.piece.is_some() && i.shown)
        .filter(|i| x >= i.at[0] && x <= i.at[0] + i.at[2] && y >= i.at[1] && y <= i.at[1] + i.at[3])
        .min_by(|a, b| off(a).total_cmp(&off(b)))
}

/// How dark the words on this piece are when its range moves for them (p622: its own words, so whatever is behind a button, the
/// words on it can be read); below 0: it stays as it is.
fn words_range(p: &Piece, pk: (usize, usize)) -> f32 {
    // (p634: a menu's words go by its sheet)
    match sheet_of(p) {
        2 => return 1.0,
        1 => return 0.0,
        _ => {}
    }
    // (p625: with the grey tint the words are white whatever is behind: all of that window's glass keeps dark enough for them)
    if is_grey(p) {
        return 0.0;
    }
    if !has_words_of_its_own(p, pk) {
        return -1.0;
    }
    let one = INKS.lock().ok().and_then(|g| {
        let mine = g.iter().find(|i| i.hwnd == p.hwnd && i.piece == Some(pk.1) && i.shown);
        mine.map(|i| i.light.now())
    });
    one.unwrap_or_else(|| ink(p.hwnd))
}

/// The windows whose words are on their way from one look to the other draw again with the glass, until they are there.
fn ink_tell() {
    let Ok(mut g) = INKS.lock() else { return };
    let mut more = false;
    // (a window is told once, however many of its buttons change)
    let mut told: Vec<isize> = Vec::new();
    for i in g.iter_mut().filter(|i| i.light.since.is_some() || i.deep.since.is_some() || i.recolour) {
        // (p627: another colour for its rims: told once, and nothing more to draw for the glass)
        let turning = i.light.since.is_some() || i.deep.since.is_some();
        i.recolour = false;
        // (told once more after the last step, so it ends exactly there)
        for t in [&mut i.light, &mut i.deep] {
            if t.since.is_some_and(|t| t.elapsed().as_secs_f32() >= INK_TIME) {
                t.since = None;
            }
        }
        more |= turning;
        if told.contains(&i.hwnd) {
            continue;
        }
        told.push(i.hwnd);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(HWND(i.hwnd as *mut _)),
                WM_INK,
                windows::Win32::Foundation::WPARAM(0),
                LPARAM(0),
            );
        }
    }
    // (or something changed behind one too soon after it was looked at: it is looked at again in a moment)
    more |= g.iter().any(|i| i.stale && i.shown);
    drop(g);
    if more {
        redo();
    }
}

thread_local! {
    /// The tiny picture the brightness is read from (4 x 4: one to draw into, one the processor can read), for
    /// the drawing device it was made on, and when it was last read.
    static PROBE: RefCell<Option<(usize, ID2D1Bitmap1, ID2D1Bitmap1)>> = const { RefCell::new(None) };
    static PROBE_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}
/// The "Glass rim width" setting: how wide the band at the rim that bends is (screen pixels), and the "Glass bend
/// depth" setting: how far past the rim the very edge looks, in bands, with the bend slider at its end.
static GLASS_BAND: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x41C0_0000); // 24
static GLASS_PULL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0

/// Settings: how wide the glass's bending rim is (screen pixels) and how deep it bends.
pub fn set_glass_shape(band: f32, pull: f32) {
    let band = if band.is_finite() { band.clamp(8.0, 160.0) } else { 24.0 };
    let pull = if pull.is_finite() { pull.clamp(0.3, 4.0) } else { 1.0 };
    GLASS_BAND.store(band.to_bits(), std::sync::atomic::Ordering::Relaxed);
    GLASS_PULL.store(pull.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

fn glass_band() -> f32 {
    f32::from_bits(GLASS_BAND.load(std::sync::atomic::Ordering::Relaxed))
}

fn glass_pull() -> f32 {
    f32::from_bits(GLASS_PULL.load(std::sync::atomic::Ordering::Relaxed))
}

/// How much harder the Control Center's glass bends at its corners (0 as usual; more while its white rims are off, to
/// make up for them).
static CORNER_EXTRA: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Sets how much harder the Control Center's glass bends at its corners (the shapes are made again when it changes).
pub fn set_corner_extra(v: f32) {
    let v = if v.is_finite() { v.clamp(0.0, 3.0) } else { 0.0 };
    CORNER_EXTRA.store(v.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

fn corner_extra() -> f32 {
    f32::from_bits(CORNER_EXTRA.load(std::sync::atomic::Ordering::Relaxed))
}

/// The live glass bends the way real glass does: how far a ray is shifted at each depth of the rim (Snell's law, the
/// table from the Glass settings), and a counter that moves when it changes (the shapes are made again).
static SNELL: Mutex<Option<[f32; 65]>> = Mutex::new(None);
static SNELL_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Settings -> Glass: the glass's index of refraction, its edge thickness and roundness (Snell's law).
pub fn set_snell(ior: f32, thick: f32, round: f32) {
    let ok = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    let lut = crate::refract::snell_lut(ok(ior, 1.05, 2.4, 1.5), ok(thick, 0.3, 4.0, 1.0), ok(round, 2.0, 6.0, 2.0));
    let mut g = SNELL.lock().unwrap_or_else(|p| p.into_inner());
    if g.as_ref() != Some(&lut) {
        *g = Some(lut);
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How much the Control Center's glass blurs (screen pixels; the clear look blurs more gently).
static CC_BLUR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x4100_0000); // 8.0

/// Sets how much the Control Center's glass blurs (its shapes are made again when it changes).
pub fn set_cc_blur(px: f32) {
    let px = if px.is_finite() { px.clamp(1.0, 20.0) } else { 8.0 };
    if CC_BLUR.swap(px.to_bits(), std::sync::atomic::Ordering::Relaxed) != px.to_bits() {
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The clear look's refraction (Wacos's): an 18 px band that squeezes what is behind it hard toward the edge, no turn.
static CLEAR_BEND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// How much the clear look's corners spread what is behind them along the rim (the best match to the screenshot).
const CLEAR_SPREAD: f32 = 0.0;

/// The clear look, as measured on Apple's Control Center: right at the rim the glass shows what lies this share of the
/// piece's shorter side further in (past the middle, so the far side shows there, turned round and small)...
/// (p634: 0.91, with `CLEAR_DEPTH` 0.275 and `CLEAR_CURVE` 2.63: fitted once more, all three at once and pixel on pixel, on four pictures of its
/// Control Center over a page and over a desktop: half of what was still off is gone. They were 0.8, 0.23 and 2.35.)
const CLEAR_REACH: f32 = 0.91;

/// ...over a band this share of the shorter side...
// p630: Apple's own lens, measured on its Control Center: as thick round a curve as along a straight edge.
/// (p630: 0.23, and `CLEAR_CURVE` 2.35, both measured on Apple's real Control Center against the bare desktop behind it, on round buttons,
/// pills, wide sliders and the music tile alike: one lens for all of them. It was 0.3 and 2: a wider, flatter edge.)
const CLEAR_DEPTH: f32 = 0.275;

/// p630: lists, banners and the launcher's plain glass keep the edge they had: Apple's lists and banners are thin sheets, not thick
/// buttons, and bend next to nothing.
const SHEET_EDGE: (f32, f32, f32) = (0.3, 2.0, 0.8);

/// How far in the glass looks at depth `s` (0 at its edge), as a share of the most: all of it right at the edge, easing to nothing
/// where the band ends. (p622: up to the very edge again, as asked: 621 left a thin strip along it that did not bend.)
fn clear_pull(s: f32, band: f32, curve: f32) -> f32 {
    (1.0 - (s / band.max(0.5)).clamp(0.0, 1.0)).powf(curve)
}

/// ...easing to nothing as (1 - depth)^this, so the middle shows what is behind exactly.
/// (p630: the same round a curve as along a straight edge, as Apple's: 617 let a round button bend a third as far as a pill's long side,
/// against a ring that a word right behind it can make, and that left every round button and round end flat.)
const CLEAR_CURVE: f32 = 2.63;

/// A big piece's edge is as thick as a Control Center button's (this many times the widest band), so a menu's rim does
/// not show the whole menu.
const CLEAR_THICK: f32 = 2.4;

/// The clear look's band at most (screen pixels): a fifth of a Control Center button.
static CLEAR_BAND: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x41BB_3333); // 23.4

/// Sets the clear look's widest band (screen pixels; the shapes are made again when it changes).
pub fn set_clear_band(px: f32) {
    let px = if px.is_finite() { px.clamp(4.0, 80.0) } else { 23.4 };
    if CLEAR_BAND.swap(px.to_bits(), std::sync::atomic::Ordering::Relaxed) != px.to_bits() {
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Turns the clear look's refraction on or off (the shapes are made again when it changes).
pub fn set_clear_bend(on: bool) {
    if CLEAR_BEND.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Thick glass: the clear look's bend grows with the piece's size, like thicker glass (Apple's way).
static THICK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turns the thick look on or off (the shapes are made again when it changes).
pub fn set_thick_glass(on: bool) {
    if THICK.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The macOS 26 look (Settings -> Glass): a stronger rainbow at the edges (also in lighter mode) and a slightly wider bend.
static TAHOE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turns the macOS 26 look on or off (the shapes are made again when it changes).
pub fn set_tahoe(on: bool) {
    if TAHOE.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        SNELL_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        redo();
    }
}

/// Settings -> Glass -> "Glass: one-pass shader": the live glass drawn by one small shader (much less work for the graphics card),
/// or by Direct2D's own effects one after another as before. Either way it looks the same.
static ONE_PASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turns the one-pass shader on or off.
pub fn set_one_pass(on: bool) {
    if ONE_PASS.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        redo();
    }
}

/// Lighter mode: what moves behind the glass is redrawn about 60 times a second, one bend instead of three (no colour
/// fringe), and the frost worked out at half the detail.
static LITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// A picture was left undrawn: the catch-up redraw waits a little longer, so it only draws when no new picture follows.
static TAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns lighter mode on or off.
pub fn set_lite(on: bool) {
    if LITE.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        redo();
    }
}

fn snell_gen() -> i32 {
    (SNELL_GEN.load(std::sync::atomic::Ordering::Relaxed) % 256) as i32
}

/// A colour matrix that makes colours `s` times as saturated (as Direct2D wants it: 20 numbers, as bytes).
#[allow(dead_code)]
fn sat_bytes(s: f32) -> Vec<u8> {
    let (lr, lg, lb) = (0.2126f32, 0.7152f32, 0.0722f32);
    let mx: [f32; 20] = [
        lr * (1.0 - s) + s,
        lr * (1.0 - s),
        lr * (1.0 - s),
        0.0,
        lg * (1.0 - s),
        lg * (1.0 - s) + s,
        lg * (1.0 - s),
        0.0,
        lb * (1.0 - s),
        lb * (1.0 - s),
        lb * (1.0 - s) + s,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    mx.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Settings: how much the launcher's bottom edge stretches what leaves (0 = it refracts like the other edges, 1 = full)
/// and how much colour fringe (rainbow) the live glass has at its edges (0 = none, 1 = strong).
static STRETCH_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0
static FRINGE_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3EB3_3333); // 0.35

/// Settings -> the launcher's bottom stretch (0 - 1) and the live glass's colour fringe (0 - 1).
pub fn set_stretch_fringe(stretch: f32, fringe: f32) {
    let ok = |v: f32, d: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { d };
    STRETCH_K.store(ok(stretch, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
    FRINGE_K.store(ok(fringe, 0.35).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// The bottom stretch in twentieths (it is part of the shape's key, so a change makes the shapes again).
fn stretch_q() -> i32 {
    (f32::from_bits(STRETCH_K.load(std::sync::atomic::Ordering::Relaxed)) * 20.0).round() as i32
}

/// How strong the clear look's rainbow is, as a share of the settings' (Apple's Control Center shows only a faint one).
const CLEAR_RAINBOW: f32 = 0.15;

/// p627: the launcher's glass (its bar, its results, the Applications and "Show Results"): a lens worked out in the shader itself for the
/// shape the piece has in each picture (see `glassfx::Lens`), with 0x30 the bar, 0x10 or 0x20 the results (0x20: their blur gets lighter
/// all the way down, a setting) and 0x80 the light glass. A PC that cannot make it has the launcher's glass as it was (7).
pub const LENS: u8 = 12;

/// How thick that glass is (points, for a piece at least as large), and how wide its bent edge is and how far that looks in, as shares of
/// it. (A smaller piece is as thick as it is tall.)
/// p633: read anew off three pictures of macOS 27's Spotlight, in 14 places, against the very wallpaper behind it (it moves, and 627
/// had measured against another moment of it: 43 points of pull right at the sides). Apple's looks 14 points in at the sides, 24 round the
/// corners (the shader's 1.4), falls off steeply and is gone 42 in; its error over those places went from 3.4 times the least there can be
/// to 1.4 times.
const LENS_DEEP: f32 = 54.0;
const LENS_BAND: f32 = 0.78;
const LENS_REACH: f32 = 0.26;
/// How far from a corner the bend begins to turn round it (points).
const LENS_TURN: f32 = 92.0;
/// Its blur (points; how far a sharp edge spreads): one true Gaussian for the whole piece (p633: 8.2 before, and lighter at the edges, which
/// Apple's is not).
const LENS_BLUR: f32 = 12.0;
/// p633: Apple's search bar goes over into a sharper picture toward its foot, up to this much of it, and does not bend it there; and
/// how sharp that is, as a share of the blur (0x20: the results that clear toward their foot, a setting).
/// p635: read off three films of it over pages of text: 3 to 5 points soft, a fifth to a third of it. 633 had measured it over a photo, where a
/// sharp picture looks the same as a soft one: words behind the bar could be read at its foot.
const LENS_CLEAR: f32 = 0.35;
const LENS_SHARP: f32 = 0.33;
const LENS_FOOT_BLUR: f32 = 0.33;
/// p635: Siri's panel is the same glass, but its blur grows from its edge inwards and it bends nothing: right at the edge the words behind it
/// can be read, 14 points in they are 3 to 4 points soft, 30 in 5, 50 in 8, and from 60 on it is all there is, 9.5 points. Measured in a sharp
/// picture of it over a page of text (two lines of words) and in a film over a row of a list (its two long edges), which agree to within half
/// a point. (22 to 36 pixels everywhere before: so much that nothing showed any more what it was, and no edge.) What share of the blur the
/// lighter picture has, how deep in the picture as it is has gone over into that, and from where to where the full blur takes over (points).
const CARD_BLUR: f32 = 9.5;
const CARD_MID: f32 = 0.47;
const CARD_NEAR: f32 = 22.0;
const CARD_FULL: (f32, f32) = (20.0, 65.0);
/// How much richer its colours are than those behind it.
const LENS_SAT: f32 = 1.4;

/// How many pixels a point of the launcher has.
static LENS_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);
/// This PC can make the lens (known once the glass has started).
static LENS_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// p636: the Droppy look's open island and the pill under it: the same lens with a narrower, steeper edge and hardly any blur. Fitted to
/// two moments of its film (760 by 350 pixels each, over a drawing with fine lines): with these numbers the picture worked out is 4 levels
/// of 255 off the filmed one, without any bend 6.6 to 11. Its bend begins 19 points in and looks 37 points in at the very edge.
pub const DROP: u8 = LENS | 0x40;
const DROP_BAND: f32 = 18.0;
const DROP_REACH: f32 = 39.4;
const DROP_BLUR: f32 = 0.77;
const DROP_SAT: f32 = 1.15;
/// How much lighter it is than what is behind it (0 - 1). Its newest films (weather, stats, tray and widgets, all of 16 December 2026)
/// lift a wall of (16, 20, 215) to (45, 51, 250); the ones before them had no lift and a little black instead.
const DROP_LIFT: f32 = 0.13;
/// A piece at least this high (points) has all of that bend; a lower one (the pill) as much less of it.
const DROP_FULL: f32 = 58.0;
/// The Droppy look is drawn with this many pixels to a point.
static DROP_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

pub fn set_drop_scale(scale: f32) {
    let k = if scale.is_finite() { scale.clamp(0.5, 8.0) } else { 1.0 };
    if DROP_SCALE.swap(k.to_bits(), std::sync::atomic::Ordering::Relaxed) != k.to_bits() {
        moved();
    }
}

fn is_drop(style: u8) -> bool {
    style & 0x4F == DROP
}

/// The launcher is drawn with this many pixels to a point.
pub fn set_lens_scale(scale: f32) {
    let k = if scale.is_finite() { scale.clamp(0.5, 6.0) } else { 1.0 };
    if LENS_SCALE.swap(k.to_bits(), std::sync::atomic::Ordering::Relaxed) != k.to_bits() {
        moved();
    }
}

fn lens_scale() -> f32 {
    f32::from_bits(LENS_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

/// Whether pieces of this style are drawn by the lens now.
fn is_lens(style: u8) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    style & 15 == LENS && LENS_OK.load(Relaxed) && ONE_PASS.load(Relaxed) && CLEAR_BEND.load(Relaxed)
}

/// The kind of glass a piece has where the lens cannot be made.
fn without_lens(style: u8) -> u8 {
    if style & 15 == LENS {
        style & 0xB0 | 0x40 | 7
    } else {
        style
    }
}

/// The lens of a piece `half` its size and `rad` round (small pixels) with its middle at `mid`, and how far its edge looks in.
fn lens_of(mid: (f32, f32), half: (f32, f32), rad: f32, style: u8) -> (crate::glassfx::Lens, f32) {
    if is_drop(style) {
        let pt = f32::from_bits(DROP_SCALE.load(std::sync::atomic::Ordering::Relaxed)) / DOWN;
        let k = (half.0.min(half.1) * 2.0 / (DROP_FULL * pt)).min(1.0) * pt;
        let lens = crate::glassfx::Lens {
            mid,
            half,
            rad,
            turn: LENS_TURN * pt,
            band: DROP_BAND * k,
            blur: (-2.0, -1.0),
            foot: 1.0,
            thin: 0.0,
            clear: 0.0,
            near: 0.0,
        };
        return (lens, DROP_REACH * k);
    }
    let pt = lens_scale() / DOWN;
    let short = half.0.min(half.1);
    let bar = style & 0x30 == 0x30;
    let deep = (short * 2.0).min(LENS_DEEP * pt);
    if style & 0x30 == 0 {
        // (p635: Siri's panel; a small one, as it opens, has all of its blur in its middle too)
        let k = (short / (CARD_FULL.1 * pt)).min(1.0) * pt;
        let blur = (CARD_FULL.0 * k, CARD_FULL.1 * k);
        let (turn, near) = (LENS_TURN * pt, CARD_NEAR * k);
        return (
            crate::glassfx::Lens { mid, half, rad, turn, band: 1.0, blur, foot: 1.0, thin: 0.0, clear: 0.0, near },
            0.0,
        );
    }
    let lens = crate::glassfx::Lens {
        mid,
        half,
        rad,
        turn: LENS_TURN * pt,
        band: deep * LENS_BAND,
        // (the one blur right from the edge)
        blur: (-2.0, -1.0),
        foot: if bar { 0.0 } else { f32::from_bits(STRETCH_K.load(std::sync::atomic::Ordering::Relaxed)) },
        thin: if style & 0x30 == 0x20 { 1.0 } else { 0.0 },
        clear: if bar { LENS_CLEAR } else { 0.0 },
        near: 0.0,
    };
    (lens, deep * LENS_REACH)
}

/// How far apart the three colours bend (0.08 at the strongest setting).
fn split() -> f32 {
    let f = f32::from_bits(FRINGE_K.load(std::sync::atomic::Ordering::Relaxed));
    // (the macOS 26 look: a clear rainbow at the edges, whatever the setting)
    let f = if TAHOE.load(std::sync::atomic::Ordering::Relaxed) { f.max(0.9) } else { f };
    0.08 * f
}

/// Settings (Apple's Liquid Glass): how much the live glass blurs (x the usual), the tint's hue (degrees) and strength (0 =
/// clear glass), whether the refraction grows in as glass appears, how much glass swells when pressed (the jelly), and whether
/// the highlights take their light from the pointer.
static BLUR_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0
static TINT_HUE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x4352_0000); // 210
static TINT_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static JELLY_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0
static MATERIALIZE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Settings -> the Liquid Glass settings (see the statics above).
pub fn set_liquid(blur_k: f32, tint_hue: f32, tint: f32, jelly: f32, materialize: bool) {
    let ok = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    use std::sync::atomic::Ordering::Relaxed;
    // (0: no blur at all, clear glass; 3: three times the usual)
    BLUR_K.store(ok(blur_k, 0.0, 3.0, 1.0).to_bits(), Relaxed);
    TINT_HUE.store(ok(tint_hue, 0.0, 360.0, 210.0).to_bits(), Relaxed);
    TINT_K.store(ok(tint, 0.0, 1.0, 0.0).to_bits(), Relaxed);
    JELLY_K.store(ok(jelly, 0.0, 2.0, 1.0).to_bits(), Relaxed);
    MATERIALIZE.store(materialize, Relaxed);
}

/// Pieces of glass with a look of their own (a desktop widget's tint and saturation): the window, then the tint's hue (degrees),
/// its strength (0 - 1) and the colour saturation.
static LOOKS: Mutex<Vec<(isize, [f32; 3])>> = Mutex::new(Vec::new());

/// Gives the glass of a window a look of its own (`None`: the settings' look again). The glass is drawn again when it changed.
pub fn set_window_look(hwnd: isize, look: Option<[f32; 3]>) {
    let ok = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    let look = look.map(|l| [ok(l[0], 0.0, 360.0, 210.0), ok(l[1], 0.0, 1.0, 0.0), ok(l[2], 0.0, 3.0, 1.8)]);
    let changed = {
        let mut g = LOOKS.lock().unwrap_or_else(|p| p.into_inner());
        let at = g.iter().position(|e| e.0 == hwnd);
        match (at, look) {
            (Some(i), Some(l)) if g[i].1 == l => false,
            (Some(i), Some(l)) => {
                g[i].1 = l;
                true
            }
            (Some(i), None) => {
                g.remove(i);
                true
            }
            (None, Some(l)) => {
                g.push((hwnd, l));
                true
            }
            (None, None) => false,
        }
    };
    if changed {
        moved();
    }
}

/// Windows' "Animation effects" are off: glass fades but nothing in it moves (no swell, no bend growing in, no light travelling
/// with the pointer), whatever the settings above say.
static STILL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells the glass whether Windows' animations are off.
pub fn set_still(on: bool) {
    STILL.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn still() -> bool {
    STILL.load(std::sync::atomic::Ordering::Relaxed)
}

/// How much glass swells when it is pressed (1 = as designed, 0 = not at all).
pub fn jelly() -> f32 {
    if still() {
        return 0.0;
    }
    f32::from_bits(JELLY_K.load(std::sync::atomic::Ordering::Relaxed))
}

/// p622: Apple's Liquid Glass slider: 0 clear glass (as it always was) - 1 tinted.
static TINTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Settings -> the Liquid Glass slider. The glass is drawn again when it changed.
pub fn set_tinted(v: f32) {
    let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    if TINTED.swap(v.to_bits(), std::sync::atomic::Ordering::Relaxed) != v.to_bits() {
        moved();
    }
}

fn tinted() -> f32 {
    f32::from_bits(TINTED.load(std::sync::atomic::Ordering::Relaxed))
}

/// p622: how much of the glass the tint covers with the slider at `s`, measured from Apple's settings: a straight line from none to
/// a good half (what is behind keeps 48 % of its contrast).
const VEIL: f32 = 0.52;

/// p622: the blur with the slider at the tinted end (screen pixels). Apple's edges are spread over 23 points there.
const TINTED_BLUR: f32 = 14.0;

/// p622: how much of that blur there is with the slider at `s`, from the same recording (how wide a sharp edge behind the glass
/// becomes, 40 places of the knob, both ways): it starts with the tint, right from the clear end, and comes on faster in the last
/// fifth.
fn tinted_blur(s: f32) -> f32 {
    let s = s.clamp(0.0, 1.0);
    0.65 * s + 0.35 * s.powi(7)
}

/// p623: what the slider adds to the blur of any glass at the tinted end at least (screen pixels): as much as to the Control Center's.
/// Glass that blurs a lot by itself (a menu, the launcher's results, Siri's card) had little of it or nothing: it was only brought up
/// to `TINTED_BLUR`, and some of it is past that already.
const TINTED_MORE: f32 = 8.5;

/// p622: the blur (small pixels) of a piece that blurs `own` by itself: never less than its own.
fn with_tint(own: f32, s: f32) -> f32 {
    own + (TINTED_BLUR / DOWN - own).max(TINTED_MORE / DOWN) * tinted_blur(s)
}

/// p622: how much tint this piece has and how light that is (0 black - 1 white). White under dark words, almost black under white
/// ones, so the words stay as easy to read. The orbs, the lenses on the buttons and the blur behind the Control Center have none.
fn piece_veil(p: &Piece, pk: (usize, usize)) -> (f32, f32) {
    let s = tinted();
    if s <= 0.0 || matches!(p.style & 15, 3 | 6 | 10 | 11) || is_drop(p.style) {
        return (0.0, 0.0);
    }
    // (the launcher, Siri and the desktop widgets always have white words)
    let ink = if !words_on(p.style) || is_widget(p.hwnd) {
        0.0
    } else {
        let own = words_range(p, pk);
        if own >= 0.0 {
            own
        } else {
            ink(p.hwnd)
        }
    };
    (s, 0.09 + (0.975 - 0.09) * ink)
}

/// The windows whose glass is drawn with the grey tint (the Control Center's and the dock's, see `menubar::grey_here`).
static GREYED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// p624: this window's glass has the grey tint now, or has not: its words are white then whatever is behind it. (p627: and so is the
/// grey: as asked, always there, as Apple's; 625 had it only over something light.)
pub fn set_greyed(hwnd: isize, on: bool) {
    let mut g = GREYED.lock().unwrap_or_else(|p| p.into_inner());
    let at = g.iter().position(|h| *h == hwnd);
    match (on, at) {
        (true, None) => g.push(hwnd),
        (false, Some(i)) => {
            g.swap_remove(i);
        }
        _ => return,
    }
    drop(g);
    // (what counts as light is another now: looked at afresh)
    for i in INKS.lock().unwrap_or_else(|p| p.into_inner()).iter_mut().filter(|i| i.hwnd == hwnd) {
        i.shown = false;
    }
    redraw_all();
    redo();
}

fn greyed(hwnd: isize) -> bool {
    GREYED.lock().unwrap_or_else(|p| p.into_inner()).contains(&hwnd)
}

/// The dock's window, if it has its own light grey tint (else 0).
static DOCK_GREY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// p634: and the app switcher's: Apple's is the dock's glass (white is 229 behind both, a dark window's 50 is 76).
static SWITCH_GREY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// p628: the dock's grey is its own now, as asked, a light one (`glassfx::GREY_DOCK`; p633: Apple's): with the Control Center's it was a grey
/// bar. Nothing else of the Control Center's goes with it: over something light the dock stays light, and its lines and dots turn dark.
pub fn set_dock_grey(hwnd: isize, on: bool) {
    dock_glass(&DOCK_GREY, hwnd, on);
}

/// p635: whether Windows is in dark mode: the dock and the app switcher have Apple's dark tint then, and white lines, dots and words whatever is
/// behind them, as Apple's have.
static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_dark(on: bool) {
    if DARK.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        redraw_all();
        redo();
    }
}

fn dock_like(hwnd: isize) -> bool {
    hwnd != 0 && [&DOCK_GREY, &SWITCH_GREY].iter().any(|g| g.load(std::sync::atomic::Ordering::Relaxed) == hwnd)
}

/// p634: the same for the app switcher.
pub fn set_switch_grey(hwnd: isize, on: bool) {
    dock_glass(&SWITCH_GREY, hwnd, on);
}

fn dock_glass(of: &std::sync::atomic::AtomicIsize, hwnd: isize, on: bool) {
    let v = if on { hwnd } else { 0 };
    if of.swap(v, std::sync::atomic::Ordering::Relaxed) != v {
        redraw_all();
        redo();
    }
}

/// How much grey there is in this window's glass (0: none).
fn grey_of(hwnd: isize) -> f32 {
    if greyed(hwnd) {
        crate::glassfx::GREY.0
    } else if dock_like(hwnd) {
        if DARK.load(std::sync::atomic::Ordering::Relaxed) {
            crate::glassfx::GREY_DOCK_DARK.0
        } else {
            crate::glassfx::GREY_DOCK.0
        }
    } else {
        0.0
    }
}

/// p629: which piece of the Control Center's window is a list of small words (a control's page: which one it is; `usize::MAX`: none).
static LIST_PIECE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// p629: this piece of the Control Center's window is a list of small words (see `glassfx::GREY_LIST`); a menu is one anyway.
pub fn set_list_piece(at: Option<usize>) {
    LIST_PIECE.store(at.unwrap_or(usize::MAX), std::sync::atomic::Ordering::Relaxed);
}

/// p634: every menu is one of Apple's sheets (see `glassfx::SHEET_LIGHT`): 2 the light one, 1 the dark one, 0 none (Settings: no grey tint).
static SHEET: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// p634: which sheet the menus are from now on.
pub fn set_sheet(v: u8) {
    if SHEET.swap(v, std::sync::atomic::Ordering::Relaxed) != v {
        redraw_all();
        redo();
    }
}

fn sheet_of(p: &Piece) -> u8 {
    if p.style & 15 == 9 {
        SHEET.load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    }
}

/// p629: how much grey there is in this piece's glass (see `grey_of`): more in a list of small words.
fn grey_in(p: &Piece, pk: (usize, usize)) -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    if !words_on(p.style) {
        return 0.0;
    }
    match sheet_of(p) {
        2 => return crate::glassfx::SHEET_LIGHT.0,
        1 => return crate::glassfx::SHEET_DARK.0,
        _ => {}
    }
    let list = p.style & 15 == 9 || (p.hwnd == WORDS_IN.load(Relaxed) && pk.1 == LIST_PIECE.load(Relaxed));
    if list && greyed(p.hwnd) {
        crate::glassfx::GREY_LIST
    } else {
        grey_of(p.hwnd)
    }
}

/// p627: Apple's grey tint is in this piece's glass: a button, a card, a menu, a widget or the dock itself. Not the blur behind a panel,
/// the lenses on buttons or the menu bar's own strip.
fn is_grey(p: &Piece) -> bool {
    words_on(p.style) && greyed(p.hwnd)
}

fn blur_k() -> f32 {
    f32::from_bits(BLUR_K.load(std::sync::atomic::Ordering::Relaxed))
}

/// p562: four blur sliders: how much the live glass blurs in the dock, the menu bar (Control Center, its menus, the
/// widgets panel), the desktop widgets and the launcher, each times the blur of all glass (1 = as it is). p627: and a fifth, Siri's: its
/// panel (a piece of the launcher's window) and its own window.
static GROUP_BLUR: [std::sync::atomic::AtomicU32; 5] = [
    std::sync::atomic::AtomicU32::new(0x3F80_0000),
    std::sync::atomic::AtomicU32::new(0x3F80_0000),
    std::sync::atomic::AtomicU32::new(0x3F80_0000),
    std::sync::atomic::AtomicU32::new(0x3F80_0000),
    std::sync::atomic::AtomicU32::new(0x3F80_0000),
];

/// Which of the five sliders each window of glass follows (looked up once per window, by its class).
static GROUP_OF: Mutex<Vec<(isize, u8)>> = Mutex::new(Vec::new());

/// Settings -> the four blur sliders (0 - 2 each). The glass is drawn again when one changed.
pub fn set_group_blur(dock: f32, bar: f32, desk: f32, launcher: f32) {
    let mut changed = false;
    for (slot, v) in GROUP_BLUR.iter().zip([dock, bar, desk, launcher]) {
        let v = if v.is_finite() { v.clamp(0.0, 2.0) } else { 1.0 };
        changed |= slot.swap(v.to_bits(), std::sync::atomic::Ordering::Relaxed) != v.to_bits();
    }
    if changed {
        moved();
    }
}

/// p627: Settings -> Siri's own blur slider (0 - 2; before, Siri went by the launcher's).
pub fn set_siri_blur(v: f32) {
    let v = if v.is_finite() { v.clamp(0.0, 2.0) } else { 1.0 };
    if GROUP_BLUR[SIRI_GROUP].swap(v.to_bits(), std::sync::atomic::Ordering::Relaxed) != v.to_bits() {
        moved();
    }
}

/// Siri's place among the sliders.
const SIRI_GROUP: usize = 4;

fn slider(i: usize) -> f32 {
    GROUP_BLUR.get(i).map_or(1.0, |g| f32::from_bits(g.load(std::sync::atomic::Ordering::Relaxed)))
}

/// p607: the blur of the launcher's results panel (Settings; 0 - 2, 1 = as it is). p616: its own slider alone: it was
/// multiplied with the launcher's, so with both at 24% the results had 24% of 24%, next to nothing.
static RESULTS_BLUR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

/// Settings -> the results panel's blur slider.
pub fn set_results_blur(v: f32) {
    let v = if v.is_finite() { v.clamp(0.0, 2.0) } else { 1.0 };
    if RESULTS_BLUR.swap(v.to_bits(), std::sync::atomic::Ordering::Relaxed) != v.to_bits() {
        moved();
    }
}

/// How much a piece of glass of `hwnd` blurs, times the blur of all glass: its window's slider, or, for the results panel
/// (the piece whose blur fades down), the results' own. p627: Siri's panel (the launcher window's first piece, `first`) goes by Siri's; the
/// Applications, which have the same kind of glass, by the launcher's as before.
fn piece_blur(hwnd: isize, style: u8, first: bool) -> f32 {
    // (p617: the blur behind the Control Center fades out too, but goes by its own window's slider)
    // (p622: and so does the launcher's bar, 0x30)
    if style & 15 == LENS && !siri_card(style) {
        // p627: the launcher's bar by the launcher's slider, its results by their own: the same setting, the same blur; a low one still
        // blurs heavily, and "Launcher blur" adds to both
        let v = if style & 0x30 == 0x30 {
            GROUP_BLUR[3].load(std::sync::atomic::Ordering::Relaxed)
        } else {
            RESULTS_BLUR.load(std::sync::atomic::Ordering::Relaxed)
        };
        let own = f32::from_bits(LAUNCHER_BLUR.load(std::sync::atomic::Ordering::Relaxed)).clamp(0.0, 1.0);
        // (p635: the light glass keeps more of it: at half of it words behind could be read through the panel)
        let light = if style & 0x80 != 0 { 0.8 } else { 1.0 };
        most_blur(lens_slider(f32::from_bits(v)) * (1.0 + 0.35 * own) * light)
    } else if matches!(style & 0x30, 0x10 | 0x20) && style & 15 != 10 {
        most_blur(f32::from_bits(RESULTS_BLUR.load(std::sync::atomic::Ordering::Relaxed)))
    } else if siri_card(style) {
        most_blur(if first { siri_blur(slider(SIRI_GROUP)) } else { card_blur(group_blur(hwnd)) })
    } else {
        let own = group_blur(hwnd);
        // (p635: a menu's tight blur is a third of what it was; a low slider keeps as much as it had)
        let sheet = style & 15 == 9 && SHEET.load(std::sync::atomic::Ordering::Relaxed) != 0;
        let own = if sheet && own < 1.0 { card_blur(own) } else { own };
        own * as_apples(group_of(hwnd), style)
    }
}

/// p635: lays over the picture `m` is made from a very wide blur of itself (`wide` of its pixels), `share` strong: the second of the two blurs
/// of a menu (see `glassfx::sheet_veil`). It costs next to nothing: the picture is made eight times smaller first (some forty by fifty
/// pixels) and blurred there, and only when something behind the menu has changed.
fn veil(dc: &ID2D1DeviceContext, m: &Maps, share: f32, wide: f32) {
    const SMALL: f32 = 8.0;
    let mut kept = m.veil.borrow_mut();
    if kept.is_none() {
        let make = || -> Result<Veil> {
            let size = D2D_SIZE_U {
                width: (m.size.0 / SMALL).ceil().max(1.0) as u32,
                height: (m.size.1 / SMALL).ceil().max(1.0) as u32,
            };
            let room = props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET);
            unsafe {
                let small = dc.CreateBitmap(size, None, 0, &room)?;
                let soft = dc.CreateBitmap(size, None, 0, &room)?;
                let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                set_enum(&blur, 1, 0)?;
                set_enum(&blur, 2, 1)?;
                blur.SetInput(0, &small.cast::<ID2D1Image>()?, true);
                Ok(Veil { small, soft, img: output(&blur)?, blur })
            }
        };
        *kept = make().ok();
    }
    let Some(v) = kept.as_ref() else { return };
    let whole = D2D_RECT_F { left: 0.0, top: 0.0, right: m.size.0, bottom: m.size.1 };
    unsafe {
        let _ = set_f32(&v.blur, 0, wide / SMALL);
        let part = v.small.GetSize();
        let to = D2D_RECT_F { left: 0.0, top: 0.0, right: part.width, bottom: part.height };
        dc.SetTarget(&v.small);
        dc.DrawBitmap(&m.crop, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        dc.SetTarget(&v.soft);
        dc.DrawImage(&v.img, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_COPY);
        dc.SetTarget(&m.crop);
        dc.DrawBitmap(&v.soft, Some(&whole), share, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
    }
}

/// p622: how much Siri's card blurs what is behind it (screen pixels, with its slider at 100 %; with the launcher's own blur at
/// nothing and at its most). 14 to 24 before, and thinning out to next to nothing at its foot.
const SIRI_BLUR: (f32, f32) = (22.0, 36.0);

/// p622: Siri's card: the launcher's glass with a stretched foot that does not fade (the results' does, the bar's too).
fn siri_card(style: u8) -> bool {
    // (p635: it is the lens glass now, of a kind of its own; the other one is for a PC that cannot make it)
    // (p636: nor the Droppy look's, which has the same 12 with 0x40)
    style & 0x30 == 0 && !is_drop(style) && (style & 15 == LENS || style & 15 == 7 && style & 0x40 != 0)
}

/// p622: how much of that blur the slider at `v` gives: a low setting still blurs heavily (24 %: half), none is none.
fn card_blur(v: f32) -> f32 {
    v.max(0.0).sqrt().min(1.2)
}

/// p635: the same for the launcher's bar and results, whose words lie on it: a low setting blurs more yet (24 %: 0.61 of Apple's 12 points, 0.49
/// before; a page of text behind it could be read), and past 100 % it goes on instead of stopping at 144.
fn lens_slider(v: f32) -> f32 {
    let v = v.clamp(0.0, 2.0);
    if v <= 1.0 {
        v.powf(0.35)
    } else {
        1.0 + 0.8 * (v - 1.0)
    }
}

/// p628: the same for Siri's own slider, which goes on past 100 %: at 200 % 2.6 times the blur (1.2 before, reached at 144 %, and still too
/// easy to see through).
fn siri_blur(v: f32) -> f32 {
    if v <= 1.0 {
        card_blur(v)
    } else {
        1.0 + 1.6 * (v.min(2.0) - 1.0)
    }
}

/// Never past three times the usual blur in all.
fn most_blur(v: f32) -> f32 {
    let all = blur_k();
    if all > 0.0 {
        v.min(3.0 / all)
    } else {
        v
    }
}

/// p616: how much of its blur the results panel keeps at its foot. The launcher's bar blurs 0.57 to 0.63 as much as the top of
/// the results, so this much is the bar's own blur: no part of the panel blurs less than the bar at the same setting. (0.35
/// before, and never more than a light blur.) `strong`: the setting that fades it all the way to a light blur keeps doing so.
const FOOT_BLUR: f32 = 0.62;

fn foot_blur(blur: f32, strong: bool) -> f32 {
    let v = blur * FOOT_BLUR;
    if strong {
        v.min(BLUR)
    } else {
        v
    }
}

/// The sliders in one number, so a change to any of them draws all the glass again.
fn group_sig() -> u32 {
    GROUP_BLUR.iter().enumerate().fold(
        RESULTS_BLUR.load(std::sync::atomic::Ordering::Relaxed).rotate_left(12)
            ^ TINTED.load(std::sync::atomic::Ordering::Relaxed).rotate_left(3),
        |s, (i, g)| s ^ g.load(std::sync::atomic::Ordering::Relaxed).rotate_left(i as u32 * 7 + 1),
    )
}

// p633: every blur, rim, fade and shade measured once more on macOS 27's own pictures and films, as asked.
/// p627: how much Apple's Control Center blurs, in points (how far a sharp edge spreads, measured in its pictures: inside the buttons over a
/// forest and over a brown wallpaper, and in the gaps between them). Ours were blurred by 5.5 and 6.5 screen pixels, more than twice that on
/// most screens.
const APPLE_BLUR: f32 = 5.0;
const APPLE_BACK: f32 = 3.7;
/// p633: a menu blurs much more, so nothing behind it can be read through it (p634: 16 points, fitted over the whole of three menus at once;
/// 18 before, from five single places: 12, 17, 20, 20 and 23). Measured against what is
/// really behind them, the menu bar's and the dock's alike.
///
/// p635: that was one blur in the place of two (see `glassfx::sheet_veil`); without a sheet (no grey tint) it is still the one.
const APPLE_MENU: f32 = 16.5;
/// p633: the dock blurs only a little: 2 points of the 44 its icons have (nine frames of a film, two sharp lines behind it).
pub const APPLE_DOCK: f32 = 2.0 / 44.0;
/// How many pixels an icon of the dock has.
static DOCK_ICON: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x4240_0000); // 48.0

/// p633: the dock's glass blurs by Apple's measure for icons of so many pixels.
pub fn set_dock_blur(icon: f32) {
    let v = if icon.is_finite() { icon.clamp(16.0, 512.0) } else { 48.0 };
    if DOCK_ICON.swap(v.to_bits(), std::sync::atomic::Ordering::Relaxed) != v.to_bits() {
        moved();
    }
}
/// How many pixels a point has where the menu bar is.
static BAR_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

/// p627: the menu bar's glass blurs by Apple's measure on a screen of this scale.
pub fn set_bar_blur(scale: f32) {
    let k = if scale.is_finite() { scale.clamp(0.5, 5.0) } else { 1.0 };
    if BAR_SCALE.swap(k.to_bits(), std::sync::atomic::Ordering::Relaxed) != k.to_bits() {
        moved();
    }
}

/// p627: what brings a piece's own blur to Apple's, with the slider at 100 %: the Control Center's buttons, the menu bar's widgets and
/// pop-ups, and the blur behind a whole panel. (p633: and the dock, and every menu.)
fn as_apples(kind: u8, style: u8) -> f32 {
    let px = f32::from_bits(BAR_SCALE.load(std::sync::atomic::Ordering::Relaxed));
    let base = || f32::from_bits(CC_BLUR.load(std::sync::atomic::Ordering::Relaxed));
    match (kind, style & 15) {
        (_, 9) => {
            let sheet = match SHEET.load(std::sync::atomic::Ordering::Relaxed) {
                2 => crate::glassfx::sheet_veil(crate::glassfx::SHEET_LIGHT.0),
                1 => crate::glassfx::sheet_veil(crate::glassfx::SHEET_DARK.0),
                _ => None,
            };
            sheet.map_or(APPLE_MENU, |s| s.2) * px / base()
        }
        (0, 8) => APPLE_DOCK * f32::from_bits(DOCK_ICON.load(std::sync::atomic::Ordering::Relaxed)) / base(),
        (1, 8) => APPLE_BLUR * px / base(),
        (1, 10) if style & 0x20 != 0 => APPLE_BACK * px / BACK_BLUR,
        _ => 1.0,
    }
}

/// How much the glass of `hwnd` blurs, times the blur of all glass: its slider (the dock, the menu bar, the desktop
/// widgets or the launcher), never past three times the usual blur in all.
fn group_blur(hwnd: isize) -> f32 {
    GROUP_BLUR
        .get(group_of(hwnd) as usize)
        .map_or(1.0, |g| most_blur(f32::from_bits(g.load(std::sync::atomic::Ordering::Relaxed))))
}

/// Which slider's window it is (9: none's).
fn group_of(hwnd: isize) -> u8 {
    {
        let mut g = GROUP_OF.lock().unwrap_or_else(|p| p.into_inner());
        match g.iter().find(|e| e.0 == hwnd) {
            Some(e) => e.1,
            None => {
                let k = match win_kind(hwnd).as_str() {
                    "DynamicNotch.Dock" => 0,
                    "DynamicNotch.MenuBar" => 1,
                    "DynamicNotch.Desk" => 2,
                    "DynamicNotch.Launcher" => 3,
                    "DynamicNotch.SiriChat" => SIRI_GROUP as u8,
                    _ => 9,
                };
                if g.len() >= 64 {
                    g.clear();
                }
                g.push((hwnd, k));
                k
            }
        }
    }
}

/// How much of the refraction shows for a piece that is `op` of the way in (materialize: it grows in as the glass appears).
fn mat_factor(op: f32) -> f32 {
    if MATERIALIZE.load(std::sync::atomic::Ordering::Relaxed) && !still() {
        // (it starts softly and settles softly: before, it began at full speed, a jump in the first frame)
        let t = op.clamp(0.0, 1.0).powf(0.6);
        t * t * (3.0 - 2.0 * t)
    } else {
        1.0
    }
}

/// The colour matrix after the blur: colours `s` times as saturated, then tinted (Apple's tinted glass: the tint takes its
/// brightness from what is behind the glass, so it stays alive), as Direct2D wants it (20 numbers, as bytes).
/// The clear look's frost at its fullest (where the screen behind is busy), and how softly it fades (small pixels).
// (p608: 0.085 before; less white over what is behind, so its colour comes through)
const FROST: f32 = 0.05;
const FROST_SOFT: f32 = 8.0;
/// How much detail is only grain (a plain wallpaper's, a video's): below it, no frost at all.
const FROST_FLOOR: f32 = 0.10;

/// p610: the glass that carries words: these turn dark where it is light behind them. The glass itself is only what is behind it,
/// blurred and bent: nothing on it turns light down any more (609 still brought a white page down to a middling grey: the
/// drawing thread was never told that the words had turned dark). The orbs' balls, the round lenses and the gaps between the
/// buttons carry none.
fn words_on(style: u8) -> bool {
    // (p611: nor the launcher's, its results' and Siri's: they are black at the top fading to clear on every screen)
    matches!(style & 15, 8 | 9)
}

/// Whether a piece gets the frost: the clear look's glass (the Control Center, the dock, the widgets, the pop-ups).
fn frost_on(style: u8) -> bool {
    matches!(style & 15, 8 | 9) && CLEAR_BEND.load(std::sync::atomic::Ordering::Relaxed)
}

/// The colour matrix turning the detail (|sharp - blurred|) into a white mask: strong enough that a little detail
/// already gives full frost (glass without the frost skips its whole making).
fn frost_bytes() -> Vec<u8> {
    let g = 7.0 / 3.0;
    let mut mx = [0f32; 20];
    for row in 0..3 {
        for col in 0..4 {
            mx[row * 4 + col] = g;
        }
    }
    // (grain is not detail: a little is taken off before anything shows)
    for col in 0..4 {
        mx[16 + col] = -FROST_FLOOR;
    }
    mx.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub(crate) fn look_bytes(s: f32, hue: f32, k: f32) -> Vec<u8> {
    let (lr, lg, lb) = (0.2126f32, 0.7152f32, 0.0722f32);
    let k = k.clamp(0.0, 1.0);
    // the tint (a vivid colour of that hue) and how much brighter it must be to keep the brightness behind it
    let h6 = (hue.rem_euclid(360.0)) / 60.0;
    let x = 1.0 - (h6 % 2.0 - 1.0).abs();
    let (r1, g1, b1) = match h6 as i32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    let (tr, tg, tb) = (0.15 + 0.85 * r1, 0.15 + 0.85 * g1, 0.15 + 0.85 * b1);
    let gain = 1.0 / (lr * tr + lg * tg + lb * tb).max(0.35);
    let sat = |row: f32, col_is_row: bool| row * (1.0 - s) + if col_is_row { s } else { 0.0 };
    let t = [tr * gain, tg * gain, tb * gain];
    let l = [lr, lg, lb];
    let mut mx = [0f32; 20];
    for (i, li) in l.iter().enumerate() {
        for c in 0..3 {
            mx[i * 4 + c] = (1.0 - k) * sat(*li, i == c) + k * li * t[c];
        }
    }
    mx[15] = 1.0;
    mx.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Sets the launcher's own blur (from the settings).
pub fn set_launcher_blur(v: f32) {
    LAUNCHER_BLUR.store(v.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// The launcher's own blur.
/// p553: the launcher always blurs with Notch-Land's own blur (so the glass blur slider changes it, like the Control
/// Center); the setting at 0 means the default strength, never Windows' blur that no slider can change.
pub fn launcher_blur() -> f32 {
    let v = f32::from_bits(LAUNCHER_BLUR.load(std::sync::atomic::Ordering::Relaxed));
    if v <= 0.0 {
        0.6
    } else {
        v
    }
}

/// Sets which way the rim bends (from the settings); the shapes are made again the next frame.
pub fn set_outward(on: bool) {
    OUTWARD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// A window with glass (its root visual and its window).
pub fn register(root: usize, hwnd: HWND) {
    ROOTS.with(|r| {
        r.borrow_mut().insert(root, hwnd.0 as isize);
    });
}

/// Piece `idx` of the window of `root` is bent with this shape ([x, y, w, h, corner radius, strength]; px in the
/// window), or no longer bent (`None`).
/// A piece of glass changed (moved, grew, shrank, came or went) since the live picture was last made.
static DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// When the last picture of the screen came in (ms on `clock_ms`, 0 = never), so a catch-up redraw that a new picture
/// has already made is skipped.
static LAST_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// p621: when the last drawing for a new picture of the screen began. What is asked for while the glass is being drawn has to be
/// drawn after it: by when that drawing ended, such a redraw looked done already and was dropped. With a video playing anywhere
/// on the screen the Control Center's words turned dark over a light page and its glass stayed dimmed for white ones.
static LAST_BEGUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The catch-up redraw is wanted (and the wake-up for its thread).
static WAKE: Mutex<bool> = Mutex::new(false);
static WAKE_CV: std::sync::Condvar = std::sync::Condvar::new();

fn clock_ms() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Notes to find the flashing, in notch.log: for the first 10 minutes after the live glass first starts (at most 20 a
/// second), each time it does something that could make it flash, with the time.
pub(crate) fn diag(what: std::fmt::Arguments) {
    use std::sync::atomic::Ordering::Relaxed;
    static SEC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let t = clock_ms();
    if t > 600_000 {
        return;
    }
    if SEC.swap(t / 1000, Relaxed) != t / 1000 {
        N.store(0, Relaxed);
    }
    if N.fetch_add(1, Relaxed) < 20 {
        crate::log!("glass diag {}.{:03}s: {}", t / 1000, t % 1000, what);
    }
}

/// A window's kind (its class name), for the notes.
pub(crate) fn win_kind(hwnd: isize) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(HWND(hwnd as *mut _), &mut name) }.max(0)
        as usize;
    String::from_utf16_lossy(&name[..n])
}

/// Called once the pieces have been placed for a frame: when one of them changed, the live picture is made again from the
/// last picture of the screen (no new one comes while the screen stands still), so no piece keeps showing the picture of
/// where it was a moment ago. The redraw runs on its own thread, so the windows' own animations never wait for it.
pub fn flush() {
    if !DIRTY.swap(false, std::sync::atomic::Ordering::Relaxed) || !running() {
        return;
    }
    // p558: glass that came or jumped (a panel opened): the windows behind it are looked up now, not at the next look
    if ST_NOW.swap(false, std::sync::atomic::Ordering::Relaxed) && see_through_on() {
        unsafe { st_scan(HWND(std::ptr::null_mut()), 0, 0, 0) };
    }
    redraw_thread();
    // p613: glass came, moved or changed: pictures at the usual rate again
    pace_usual();
    let mut w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
    *w = true;
    WAKE_CV.notify_one();
}

/// A shape was kept while it resized: draw again soon, so the exact one follows.
static REDO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// p613: how often Windows makes a picture of the screen for the glass. Each one costs the graphics card a whole screen drawn once
/// more without Notch-Land's windows and copied, even when nothing behind any glass changed (a video in the middle of the
/// screen). While that goes on, pictures come 20 times a second; the first one with something new behind the glass, or any glass
/// that comes, moves or changes, brings back the usual rate at once. (Windows holds a change back until the time is up and then
/// hands it over, as it already does for its own 16 ms.) Only where Windows can do it (Windows 11 24H2 and later).
const QUIET_MS: u32 = 50;
/// The power saver draws the glass about 45 times a second: no more pictures than that are made for it.
const SAVER_MS: u32 = 23;
/// How long nothing behind the glass has to have changed first (ms), and in at least how many pictures.
const QUIET_AFTER_MS: u64 = 800;
const QUIET_AFTER_N: u32 = 12;

#[derive(Default)]
struct Pace {
    /// pictures in a row with nothing new behind any glass, and when the first of them came (ms on `clock_ms`)
    idle: u32,
    since: u64,
}

impl Pace {
    /// A picture came in: `used` = the glass was drawn from it. How far apart they should come now (0: as Windows does).
    fn seen(&mut self, used: bool, now: u64, saver: bool) -> u32 {
        let usual = if saver { SAVER_MS } else { 0 };
        if used {
            self.idle = 0;
            return usual;
        }
        if self.idle == 0 {
            self.since = now;
        }
        self.idle = self.idle.saturating_add(1);
        if self.idle >= QUIET_AFTER_N && now.saturating_sub(self.since) >= QUIET_AFTER_MS {
            QUIET_MS
        } else {
            usual
        }
    }
}

static PACE: Mutex<Pace> = Mutex::new(Pace { idle: 0, since: 0 });
/// How far apart the pictures should come, and how far apart they were last asked for (ms, 0 = as Windows does).
static GAP_WANT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static GAP_SET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Something of the glass was drawn the last time (see `draw_in`).
static PAINTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// When the last picture of the screen came in, and when all the glass was last drawn while they come slower (ms on `clock_ms`).
static LAST_PIC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_FULL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// While the pictures come slower, all the glass is drawn once a second whatever Windows says changed (ms): should a change
/// among the pictures it left out ever go unreported, the glass is right again within that time.
const QUIET_FULL_MS: u64 = 1000;

/// The pictures come slower now.
fn quiet() -> bool {
    GAP_WANT.load(std::sync::atomic::Ordering::Relaxed) == QUIET_MS
}

/// A new capture starts at Windows' own rate.
fn pace_reset() {
    GAP_WANT.store(0, std::sync::atomic::Ordering::Relaxed);
    GAP_SET.store(0, std::sync::atomic::Ordering::Relaxed);
    *PACE.lock().unwrap_or_else(|p| p.into_inner()) = Pace::default();
}

/// The usual rate again.
fn pace_usual() {
    let saver = !crate::pacer::full_power();
    let ms = PACE.lock().unwrap_or_else(|p| p.into_inner()).seen(true, clock_ms(), saver);
    pace(ms);
}

/// Asks for pictures this far apart, when that is something new. The drawing thread passes it on to Windows (never the capture's
/// own thread, and never with the glass locked: neither may wait for the other).
fn pace(ms: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if GAP_WANT.swap(ms, Relaxed) != ms {
        redraw_thread();
        let _w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
        WAKE_CV.notify_one();
    }
}

fn gap_new() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    GAP_WANT.load(Relaxed) != GAP_SET.load(Relaxed)
}

/// Passes the wanted rate on to Windows (on the drawing thread).
fn set_gap() {
    use std::sync::atomic::Ordering::Relaxed;
    // (what Windows does by itself, read once before anything is changed; none: this Windows cannot do it)
    static USUAL: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    let want = GAP_WANT.load(Relaxed);
    GAP_SET.store(want, Relaxed);
    let session =
        SHARED.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|s| Some(s.gpu.as_ref()?.session.clone()));
    let Some(session) = session else { return };
    let usual = USUAL.get_or_init(|| {
        let t = session.MinUpdateInterval().ok().map(|t| t.Duration);
        crate::log!("glass: fewer pictures of the screen while nothing behind it changes: {}", t.is_some());
        t
    });
    let Some(usual) = *usual else { return };
    let gap = (i64::from(want) * 10_000).max(usual);
    let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: gap });
}

/// The thread that draws the glass when no new picture of the screen does (started the first time it is needed).
fn redraw_thread() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("glass-redraw".into()).spawn(glass_redraw);
    });
}

/// Asks for that redraw. (The drawing thread sleeps until it is told: it used to look for this 20 times a second, for as
/// long as the app ran.)
fn redo() {
    REDO.store(true, std::sync::atomic::Ordering::Relaxed);
    let _w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
    WAKE_CV.notify_one();
}

fn glass_redraw() {
    let asked = || REDO.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        {
            let mut w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
            if !*w && !asked() {
                while !*w && !asked() {
                    // (only the rate of the pictures is new: nothing to draw)
                    if gap_new() {
                        drop(w);
                        set_gap();
                        w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
                        continue;
                    }
                    w = WAKE_CV.wait(w).unwrap_or_else(|p| p.into_inner());
                }
                // (only asked for by the way: a moment later, together with what else changes until then)
                if !*w {
                    w = match WAKE_CV.wait_timeout(w, std::time::Duration::from_millis(25)) {
                        Ok(r) => r.0,
                        Err(p) => p.into_inner().0,
                    };
                }
            }
            *w = false;
        }
        if gap_new() {
            set_gap();
        }
        REDO.store(false, std::sync::atomic::Ordering::Relaxed);
        let asked = clock_ms();
        // (the changes of several windows in the same moment make one redraw; a picture left undrawn waits a little
        // longer, so it is only drawn if no newer one comes)
        let tail = TAIL.swap(false, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(if tail { 20 } else { 4 }));
        // a new picture of the screen came in after the change: it has drawn the pieces where they are now
        if LAST_BEGUN.load(std::sync::atomic::Ordering::Relaxed) > asked {
            continue;
        }
        let mut g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
        let s = g.get_or_insert_with(Shared::default);
        apply_pending(s);
        let Shared { gpu, pieces } = s;
        let Some(gpu) = gpu.as_ref() else { continue };
        // p556: the glass moved or changed: the picture behind it is laid together again where it is now
        if see_through_on() {
            st_compose_now(gpu, pieces);
        }
        gpu.fit_buffers();
        if let Err(e) = draw(gpu, pieces, None) {
            diag(format_args!("drawing the glass failed: {e}"));
            note_lost(&e);
        }
    }
}

/// A window with glass moved (a widget being dragged): the glass is drawn again where it is now.
pub fn moved() {
    DIRTY.store(true, std::sync::atomic::Ordering::Relaxed);
    flush();
}

pub fn place(root: usize, idx: usize, shape: Option<[f32; 6]>, style: u8, op: f32) {
    place_mixed(root, idx, shape, style, op, 1.0, [0.0; 5]);
}

/// p623: `place` for a piece that lies in front of another one of the same panel and fades by itself there: all the glass is one
/// picture, so a piece behind it shows it too, whole, however faint its own layer is. It is mixed into the picture instead, `mix` strong.
/// p624: only the part of it in `cut` (see `Piece::cut`): the blur behind the Control Center shows the picture too, and had all of a
/// page's glass in it from the first moment, while the page was still growing.
pub fn place_mixed(root: usize, idx: usize, shape: Option<[f32; 6]>, style: u8, op: f32, mix: f32, cut: [f32; 5]) {
    DIRTY.store(true, std::sync::atomic::Ordering::Relaxed);
    let Some(hwnd) = ROOTS.with(|r| r.borrow().get(&root).copied()) else {
        return;
    };
    if shape.is_some() {
        hide_from_capture(HWND(hwnd as *mut _));
    }
    // p558: a piece that came again, or jumped (another panel's place, or another size), is a new one: its layer waits
    // until its glass is drawn where it is now, so it never shows what was drawn for where it was
    let gen = placed_gen((root, idx), shape, style);
    // (only noted: the drawing thread may hold the lock for a while, and the windows must never wait for it)
    let mut q = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    match q.iter_mut().find(|e| e.0 == root && e.1 == idx) {
        Some(e) => *e = (root, idx, hwnd, shape, style, (op, mix, cut), gen),
        None => q.push((root, idx, hwnd, shape, style, (op, mix, cut), gen)),
    }
}

/// Pieces moved, made or taken away since the drawing thread last looked: (root, piece, window, shape, style). The app's
/// windows only note their changes here, so they never wait while the glass is being drawn.
type Pend = (usize, usize, isize, Option<[f32; 6]>, u8, (f32, f32, [f32; 5]), u32);
static PENDING: Mutex<Vec<Pend>> = Mutex::new(Vec::new());

/// Takes the noted changes into the pieces (with the drawing lock held).
fn apply_pending(s: &mut Shared) {
    let list = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|p| p.into_inner()));
    for (root, idx, hwnd, shape, style, (op, mix, cut), gen) in list {
        match shape {
            Some(sh) => {
                let p = s.pieces.entry((root, idx)).or_insert(Piece {
                    hwnd,
                    shape: sh,
                    style,
                    maps: None,
                    op,
                    mix,
                    cut,
                    gen,
                });
                // p558: it jumped: the shape made for where it was is not kept for it
                if p.gen != gen {
                    p.gen = gen;
                    if let Some(m) = p.maps.as_mut() {
                        if let Some(t) = Instant::now().checked_sub(std::time::Duration::from_millis(100)) {
                            m.made = t;
                        }
                    }
                }
                (p.op, p.mix, p.cut) = (op, mix, cut);
                p.hwnd = hwnd;
                p.style = style;
                p.shape = sh;
            }
            None => {
                s.pieces.remove(&(root, idx));
            }
        }
    }
}

/// A window that is made (or shows glass) while the capture runs is left out of the live picture at once, not at the
/// next check a quarter of a second later (long enough for the glass to see its own window).
pub fn hide_from_capture(hwnd: HWND) {
    // (p556: the window by window way keeps every window in screen pictures)
    if !running() || see_through_on() {
        return;
    }
    unsafe {
        let mut aff = 0u32;
        if GetWindowDisplayAffinity(hwnd, &mut aff).is_ok() && aff == WDA_NONE.0 {
            HIDDEN.with(|s| s.borrow_mut().insert(hwnd.0 as isize));
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }
}

/// p552: the pieces of glass on the screen (drawn at least once since they came), so a window shows a piece's live layer
/// only once there is something in it: never an empty, see-through moment while the capture starts.
/// p558: with the time each was put where it is (a piece drawn for another place does not count).
static SHOWN: Mutex<Vec<((usize, usize), u32)>> = Mutex::new(Vec::new());

/// p552: piece `idx` of the window `root` has been drawn (p558: where it is now).
pub fn shown(root: usize, idx: usize) -> bool {
    let Some(gen) = PLACED.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|e| e.0 == (root, idx)).map(|e| e.2)
    else {
        return false;
    };
    SHOWN.lock().unwrap_or_else(|p| p.into_inner()).contains(&((root, idx), gen))
}

/// p558: each piece as it was last put: its shape, and which time it was put there.
static PLACED: Mutex<Vec<((usize, usize), [f32; 6], u32, u32)>> = Mutex::new(Vec::new());
/// p558: each window's count of new panels (`renew`): a piece put since is a new one, wherever it is.
static EPOCH: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
static NEXT_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
/// p626: piece `idx` of the window `root` is drawn where it is now, and was put there for the panel that shows now.
pub fn settled(root: usize, idx: usize) -> bool {
    let ep = EPOCH.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|e| e.0 == root).map_or(0, |e| e.1);
    let put = PLACED.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|e| e.0 == (root, idx) && e.3 == ep);
    put && shown(root, idx)
}

/// p558: glass came or jumped: the windows behind it are looked up at once (the glass that screenshots can see).
static ST_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// p558: the number for a piece put at `shape` (`None`: taken away). A new number when it comes again, or jumps: moves
/// by more than half its size (at least 48 pixels) or grows or shrinks by a third at once. A panel's own opening,
/// zooming or swelling moves it a little each frame, which keeps the number. After `renew` every piece of the window
/// that is put again is a new one.
fn placed_gen(pk: (usize, usize), shape: Option<[f32; 6]>, style: u8) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    let ep = EPOCH.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|e| e.0 == pk.0).map_or(0, |e| e.1);
    let mut v = PLACED.lock().unwrap_or_else(|p| p.into_inner());
    let Some(sh) = shape else {
        v.retain(|e| e.0 != pk);
        return 0;
    };
    // (never more than a few hundred: only pieces on the screen are kept)
    if v.len() > 512 {
        v.clear();
    }
    let jump = |o: &[f32; 6], e: u32| {
        // (another panel in the window)
        if e != ep {
            return true;
        }
        // (a knob slides fast under the finger: only coming again counts for it)
        if style & 15 == 6 {
            return false;
        }
        // (p627: the lens is drawn for the shape it has in each picture: it stays through every change of it)
        if is_lens(style) {
            return false;
        }
        // (p618: the results grow and shrink under their upper edge: the glass that is there stays until it is drawn anew)
        if style & 0x40 != 0 && (o[0] - sh[0]).abs() + (o[1] - sh[1]).abs() + (o[2] - sh[2]).abs() < 3.0 && sh[3] > 60.0
        {
            return false;
        }
        let moved = (o[0] + o[2] * 0.5 - sh[0] - sh[2] * 0.5).abs() + (o[1] + o[3] * 0.5 - sh[1] - sh[3] * 0.5).abs();
        let sized = |a: f32, b: f32| a > 1.0 && b > 1.0 && (a > b * 1.33 || b > a * 1.33);
        moved > (o[2].min(o[3]) * 0.5).max(48.0) || sized(o[2], sh[2]) || sized(o[3], sh[3])
    };
    let new = match v.iter_mut().find(|e| e.0 == pk) {
        Some(e) if !jump(&e.1, e.3) => {
            e.1 = sh;
            return e.2;
        }
        Some(e) => {
            e.1 = sh;
            e.2 = NEXT_GEN.fetch_add(1, Relaxed);
            e.3 = ep;
            e.2
        }
        None => {
            let g = NEXT_GEN.fetch_add(1, Relaxed);
            v.push((pk, sh, g, ep));
            g
        }
    };
    ST_NOW.store(true, Relaxed);
    new
}

/// p558: the window `root` shows another panel: each of its pieces of glass that is put again is a new one, and waits
/// until it is drawn there (a piece that stays exactly where it was keeps showing).
pub fn renew(root: usize) {
    let mut v = EPOCH.lock().unwrap_or_else(|p| p.into_inner());
    match v.iter_mut().find(|e| e.0 == root) {
        Some(e) => e.1 = e.1.wrapping_add(1),
        None => v.push((root, 1)),
    }
}

/// p552: the capture keeps running until then (ms): the pointer is on the menu bar's icons, so a panel with glass may open
/// in a moment, and its glass is then ready at once.
static WARM_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// p552: start the live picture ahead (if the liquid glass is on) and keep it for 3 seconds.
pub fn warm(c: &Compositor) {
    use std::sync::atomic::Ordering::Relaxed;
    if !GLASS_ALL.load(Relaxed) || FAILED.with(|f| f.get()) {
        return;
    }
    let now = clock_ms();
    if running() && WARM_UNTIL.load(Relaxed) > now + 2500 {
        return;
    }
    WARM_UNTIL.store(now + 3000, Relaxed);
    if !running() {
        let _ = source(c);
    }
}

/// The capture is running.
pub fn running() -> bool {
    SURFACE.with(|s| s.borrow().is_some())
}

/// How far the picture must be moved to lie under the window of `root` (the screen's corner from the window's).
pub fn offset(root: usize) -> Option<(f32, f32)> {
    if !running() {
        return None;
    }
    let hwnd = ROOTS.with(|r| r.borrow().get(&root).copied())?;
    let origin = ORIGIN.with(|o| o.get());
    let mut wr = RECT::default();
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut wr) }.ok()?;
    Some(((origin.0 - wr.left) as f32, (origin.1 - wr.top) as f32))
}

/// The live picture (it starts the capture if it is not running); None when this PC cannot capture.
pub fn source(c: &Compositor) -> Option<ICompositionSurface> {
    if FAILED.with(|f| f.get()) {
        return None;
    }
    if let Some(s) = SURFACE.with(|x| x.borrow().clone()) {
        return Some(s);
    }
    match start(c) {
        Ok(s) => {
            SURFACE.with(|x| *x.borrow_mut() = Some(s.clone()));
            crate::log!("glass bend: live picture started");
            diag(format_args!("the live picture started"));
            Some(s)
        }
        Err(e) => {
            crate::log!("glass bend: the screen cannot be captured ({e}); the plain glass stays");
            FAILED.with(|f| f.set(true));
            None
        }
    }
}

/// "Something went wrong" (E_FAIL), for a missing piece.
pub fn fail() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005_u32 as i32))
}

fn props(alpha: D2D1_ALPHA_MODE, opts: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: alpha },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: opts,
        colorContext: ManuallyDrop::new(None),
    }
}

const CLEAR: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };

/// The 4 x 4 picture to draw the screen behind the glass into (made once per drawing device).
fn probe_target(dc: &ID2D1DeviceContext) -> Option<ID2D1Bitmap1> {
    let id = dc.as_raw() as usize;
    PROBE.with(|p| {
        let mut p = p.borrow_mut();
        if p.as_ref().map_or(true, |x| x.0 != id) {
            *p = None;
            unsafe {
                let size = D2D_SIZE_U { width: 4, height: 4 };
                let t = dc
                    .CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET))
                    .ok()?;
                let read = D2D1_BITMAP_OPTIONS(D2D1_BITMAP_OPTIONS_CPU_READ.0 | D2D1_BITMAP_OPTIONS_CANNOT_DRAW.0);
                let c = dc.CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, read)).ok()?;
                *p = Some((id, t, c));
            }
        }
        p.as_ref().map(|x| x.1.clone())
    })
}

/// Read how bright the 4 x 4 picture is (after it was drawn) and keep it for the launcher.
fn read_probe(small: &ID2D1Bitmap1) {
    PROBE_AT.with(|t| t.set(Some(Instant::now())));
    let Some(cpu) = PROBE.with(|p| p.borrow().as_ref().map(|x| x.2.clone())) else { return };
    unsafe {
        if cpu.CopyFromBitmap(None, small, None).is_err() {
            return;
        }
        let Ok(map) = cpu.Map(D2D1_MAP_OPTIONS_READ) else { return };
        let mut sum = 0.0f32;
        for y in 0..4usize {
            let row = map.bits.add(y * map.pitch as usize);
            for x in 0..4usize {
                let px = row.add(x * 4);
                sum += 0.0722 * f32::from(*px) + 0.7152 * f32::from(*px.add(1)) + 0.2126 * f32::from(*px.add(2));
            }
        }
        let _ = cpu.Unmap();
        LUMA.store((sum / (16.0 * 255.0)).clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

thread_local! {
    /// p609: as `PROBE`, a cell of 4 x 4 for each window that is looked at.
    static INK_PIC: RefCell<Option<(usize, ID2D1Bitmap1, ID2D1Bitmap1)>> = const { RefCell::new(None) };
}
/// At most this many windows and buttons are looked at in one go.
const INK_CELLS: usize = 32;

/// Whose words are looked at: a window (`None`) or one of its buttons, its piece of glass, and where that is in the window.
type InkOf = (isize, Option<usize>, (usize, usize), [f32; 4]);

fn ink_target(dc: &ID2D1DeviceContext) -> Option<ID2D1Bitmap1> {
    let id = dc.as_raw() as usize;
    INK_PIC.with(|p| {
        let mut p = p.borrow_mut();
        if p.as_ref().map_or(true, |x| x.0 != id) {
            *p = None;
            unsafe {
                let size = D2D_SIZE_U { width: 4, height: 4 * INK_CELLS as u32 };
                let t = dc
                    .CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET))
                    .ok()?;
                let read = D2D1_BITMAP_OPTIONS(D2D1_BITMAP_OPTIONS_CPU_READ.0 | D2D1_BITMAP_OPTIONS_CANNOT_DRAW.0);
                let c = dc.CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, read)).ok()?;
                *p = Some((id, t, c));
            }
        }
        p.as_ref().map(|x| x.1.clone())
    })
}

/// Which windows' glass is looked at in this picture (`now`: each window's biggest piece of clear glass, and each button of the
/// Control Center; `hit`: whether what is behind a piece changed).
fn ink_due(now: &[InkOf], hit: impl Fn((usize, usize)) -> bool, grey: impl Fn((usize, usize)) -> f32) -> Vec<InkOf> {
    thread_local! {
        static AT: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let Ok(mut g) = INKS.lock() else { return Vec::new() };
    if !CLEAR_BEND.load(std::sync::atomic::Ordering::Relaxed) {
        g.clear();
        return Vec::new();
    }
    for i in g.iter_mut() {
        i.shown &= now.iter().any(|n| (n.0, n.1) == (i.hwnd, i.piece));
    }
    let due = AT.with(|t| t.get().map_or(true, |a| a.elapsed().as_millis() >= 500));
    let mut out = Vec::new();
    for of @ (hwnd, piece, pk, at) in now {
        let k = match g.iter().position(|i| (i.hwnd, i.piece) == (*hwnd, *piece)) {
            Some(k) => k,
            None => {
                // (windows that are gone are not kept)
                if g.len() >= 64 {
                    g.retain(|i| i.shown);
                }
                g.push(Ink {
                    hwnd: *hwnd,
                    piece: *piece,
                    at: *at,
                    luma: -1.0,
                    light: Turn::default(),
                    deep: Turn::default(),
                    over: [[0.0; 3]; 3],
                    grey: 0.0,
                    recolour: false,
                    stale: true,
                    shown: false,
                });
                g.len() - 1
            }
        };
        let i = &mut g[k];
        // (another button in its place, in another panel: a new one)
        let moved = (0..2).any(|n| (i.at[n] + i.at[n + 2] * 0.5 - at[n] - at[n + 2] * 0.5).abs() > 40.0);
        if piece.is_some() && moved {
            i.shown = false;
        }
        i.at = *at;
        i.grey = grey(*pk);
        i.stale |= hit(*pk);
        if out.len() < INK_CELLS && (!i.shown || (due && i.stale)) {
            // (asked for once: a look that fails is not asked for over and over)
            i.stale = false;
            out.push(*of);
        }
    }
    if due && !out.is_empty() {
        AT.with(|t| t.set(Some(Instant::now())));
    }
    out
}

/// How big the picture is that the pieces are read from (small pixels): all of the Control Center fits on most screens; what does
/// not waits for the next time.
const READ: u32 = 512;

/// p614: looks for text behind these pieces, in the sharp pictures their glass is made of.
fn read_words(gpu: &Gpu, pieces: &HashMap<(usize, usize), Piece>, due: &[(usize, usize)]) {
    if due.is_empty() {
        return;
    }
    let mut kept = gpu.read.borrow_mut();
    if kept.is_none() {
        let opts = D2D1_BITMAP_OPTIONS(D2D1_BITMAP_OPTIONS_CPU_READ.0 | D2D1_BITMAP_OPTIONS_CANNOT_DRAW.0);
        let size = D2D_SIZE_U { width: READ, height: READ };
        *kept = unsafe { gpu.dc.CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, opts)) }.ok();
    }
    // (laid side by side in rows)
    let mut spots: Vec<((usize, usize), [u32; 4])> = Vec::with_capacity(due.len());
    let (mut x, mut y, mut tall) = (0u32, 0u32, 0u32);
    if let Some(cpu) = kept.as_ref() {
        for pk in due {
            let Some(m) = pieces.get(pk).and_then(|p| p.maps.as_ref()) else { continue };
            // (the piece itself, from its middle when it is bigger than the picture)
            let (iw, ih) = ((m.inner[2] - m.inner[0]).max(1.0) as u32, (m.inner[3] - m.inner[1]).max(1.0) as u32);
            let (w, h) = (iw.min(READ), ih.min(READ));
            if x + w > READ {
                (x, y, tall) = (0, y + tall, 0);
            }
            if y + h > READ {
                continue;
            }
            let (l, t) = (m.inner[0] as u32 + (iw - w) / 2, m.inner[1] as u32 + (ih - h) / 2);
            let from = D2D_RECT_U { left: l, top: t, right: l + w, bottom: t + h };
            if unsafe { cpu.CopyFromBitmap(Some(&D2D_POINT_2U { x, y }), &m.crop, Some(&from)) }.is_ok() {
                spots.push((*pk, [x, y, w, h]));
            }
            x += w;
            tall = tall.max(h);
        }
    }
    let mut found: Vec<((usize, usize), f32)> = Vec::with_capacity(spots.len());
    if let (Some(cpu), false) = (kept.as_ref(), spots.is_empty()) {
        if let Ok(map) = unsafe { cpu.Map(D2D1_MAP_OPTIONS_READ) } {
            let mut luma = Vec::new();
            for (pk, [x, y, w, h]) in &spots {
                luma.clear();
                for j in *y..y + h {
                    let row = unsafe {
                        std::slice::from_raw_parts(map.bits.add((j * map.pitch + x * 4) as usize), (w * 4) as usize)
                    };
                    luma.extend(
                        row.chunks_exact(4).map(|c| {
                            ((u32::from(c[0]) * 18 + u32::from(c[1]) * 183 + u32::from(c[2]) * 55) >> 8) as u8
                        }),
                    );
                }
                found.push((*pk, crate::words::share(&luma, *w as usize)));
            }
            let _ = unsafe { cpu.Unmap() };
        }
    }
    let mut g = WORDS.lock().unwrap_or_else(|p| p.into_inner());
    g.0 = Some(Instant::now());
    for w in g.1.iter_mut().filter(|w| due.contains(&w.pk)) {
        // (what found no room is looked at the next time; a look that fails is not asked for over and over)
        w.stale = !found.is_empty() && !found.iter().any(|f| f.0 == w.pk);
        if let Some((_, share)) = found.iter().find(|f| f.0 == w.pk) {
            w.see(*share);
        }
    }
    g.1.sort_by_key(|w| !w.stale);
}

/// So bright is it behind each of those (p622: each button takes its own look; the window with buttons, for the words on none of
/// them, goes by all of them together, also when only one of them was looked at).
fn inks_seen(all: &mut [Ink], looked: &[InkOf], lumas: &[f32]) {
    for ((hwnd, piece, ..), l) in looked.iter().zip(lumas).filter(|(o, _)| o.1.is_some()) {
        if let Some(i) = all.iter_mut().find(|i| (i.hwnd, i.piece) == (*hwnd, *piece)) {
            i.see(*l);
            i.shown = true;
        }
    }
    let mut told: Vec<isize> = Vec::new();
    for ((hwnd, ..), l) in looked.iter().zip(lumas) {
        if told.contains(hwnd) {
            continue;
        }
        told.push(*hwnd);
        // (the window itself is always the first of its own in `looked`)
        let l = together(all, *hwnd).unwrap_or(*l);
        if let Some(i) = all.iter_mut().find(|i| i.hwnd == *hwnd && i.piece.is_none()) {
            i.see(l);
            i.shown = true;
        }
    }
}

/// p627: how much another colour behind a piece has to be before its rims take it: a button's, and a whole window's (the dock and the menu
/// bar always show, so what plays behind them seldom draws them again).
const RECOLOUR: (f32, f32) = (0.06, 0.12);

/// p627: these are the colours behind each of those (see `Ink::over`).
fn overs_seen(all: &mut [Ink], looked: &[InkOf], overs: &[[[f32; 3]; 3]]) {
    for ((hwnd, piece, ..), o) in looked.iter().zip(overs) {
        let Some(i) = all.iter_mut().find(|i| (i.hwnd, i.piece) == (*hwnd, *piece)) else { continue };
        let far = i.over.iter().flatten().zip(o.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        if far >= if piece.is_some() { RECOLOUR.0 } else { RECOLOUR.1 } {
            (i.over, i.recolour) = (*o, true);
        }
    }
}

/// p627: a cell of 4 x 4 (blue, green, red, whatever: rows of `pitch` bytes) as those three colours.
fn cell_colours(row: impl Fn(usize) -> [[u8; 4]; 4]) -> [[f32; 3]; 3] {
    let mut sum = [[0.0f32; 3]; 4];
    for y in 0..4 {
        for (x, px) in row(y).iter().enumerate() {
            for c in 0..3 {
                sum[x][c] += f32::from(px[2 - c]) / (4.0 * 255.0);
            }
        }
    }
    let all = [0, 1, 2].map(|c| sum.iter().map(|s| s[c]).sum::<f32>() / 4.0);
    [all, sum[0], sum[3]]
}

/// Reads how bright it is behind each of those windows (p627: and of which colour).
fn read_inks(strip: &ID2D1Bitmap1, looked: &[InkOf]) {
    let Some(cpu) = INK_PIC.with(|p| p.borrow().as_ref().map(|x| x.2.clone())) else { return };
    let mut lumas = [0.0f32; INK_CELLS];
    let mut overs = [[[0.0f32; 3]; 3]; INK_CELLS];
    unsafe {
        if cpu.CopyFromBitmap(None, strip, None).is_err() {
            return;
        }
        let Ok(map) = cpu.Map(D2D1_MAP_OPTIONS_READ) else { return };
        for (n, (l, o)) in lumas.iter_mut().zip(&mut overs).enumerate().take(looked.len()) {
            *o = cell_colours(|y| {
                let row = map.bits.add((n * 4 + y) * map.pitch as usize);
                [0, 1, 2, 3].map(|x| [0, 1, 2, 3].map(|c| *row.add(x * 4 + c)))
            });
            *l = (0.2126 * o[0][0] + 0.7152 * o[0][1] + 0.0722 * o[0][2]).clamp(0.0, 1.0);
        }
        let _ = cpu.Unmap();
    }
    if let Ok(mut g) = INKS.lock() {
        overs_seen(&mut g, looked, &overs);
        inks_seen(&mut g, looked, &lumas);
    }
}

fn set_f32(e: &ID2D1Effect, index: u32, v: f32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_FLOAT, &v.to_le_bytes()) }
}

fn set_enum(e: &ID2D1Effect, index: u32, v: u32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_ENUM, &v.to_le_bytes()) }
}

fn output(e: &ID2D1Effect) -> Result<ID2D1Image> {
    unsafe { e.GetOutput() }
}

/// A graphics device of its own, so the capture thread never waits for (or holds up) the app's drawing.
unsafe fn make_device() -> Result<ID3D11Device> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
    let mut dev = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut dev),
        None,
        None,
    )?;
    let dev: ID3D11Device = dev.ok_or_else(fail)?;
    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok(dev)
}

fn start(c: &Compositor) -> Result<ICompositionSurface> {
    unsafe {
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(fail());
        }
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let m = mi.rcMonitor;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = interop.CreateForMonitor(mon)?;
        let d3d = make_device()?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        // one frame is enough (it is let go at once); frames arrive on Windows' capture thread
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            item.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        // (the new pictures also say which parts of the screen changed, so glass with nothing new behind it is left as it is)
        DIRTY_OK.store(
            session.SetDirtyRegionMode(windows::Graphics::Capture::GraphicsCaptureDirtyRegionMode::ReportOnly).is_ok(),
            std::sync::atomic::Ordering::Relaxed,
        );
        let small =
            (((m.right - m.left) as f32 / DOWN).ceil().max(1.0), ((m.bottom - m.top) as f32 / DOWN).ceil().max(1.0));
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: small.0 as u32,
            Height: ball_patch(small.1) as u32,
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
        let swapchain = factory.CreateSwapChainForComposition(&d3d, &desc, None)?;
        let ci: ICompositorInterop = c.cast()?;
        let surface: ICompositionSurface = ci.CreateCompositionSurfaceForSwapChain(&swapchain)?;
        let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, Some(&opts))?;
        let dc = d2d.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        // blur (0 = how much, 1 = optimisation: speed, 2 = border: hard) -> a displacement per colour (0 = scale,
        // 1 / 2 = the channels for x / y: red / green) -> a colour matrix keeping that colour (0 = the matrix,
        // 1 = alpha mode: straight, so it works on the premultiplied colours as they are) -> added together
        // (composite, 0 = mode: plus) -> alpha mask (input 1 = the mask)
        let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
        set_f32(&blur, 0, BLUR)?;
        set_enum(&blur, 1, 0)?;
        set_enum(&blur, 2, 1)?;
        // the strong blur, faded by the piece's top-to-bottom mask, over a light blur of the same picture
        let blur_light = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
        set_f32(&blur_light, 0, BLUR)?;
        set_enum(&blur_light, 1, 0)?;
        set_enum(&blur_light, 2, 1)?;
        let blur_fade = dc.CreateEffect(&CLSID_D2D1AlphaMask)?;
        let blur_img = output(&blur)?;
        blur_fade.SetInput(0, &blur_img, true);
        let mixed = dc.CreateEffect(&CLSID_D2D1Composite)?;
        mixed.SetInputCount(2)?;
        mixed.SetInput(0, &output(&blur_light)?, true);
        mixed.SetInput(1, &output(&blur_fade)?, true);
        let blurred = output(&mixed)?;

        // the frost where the screen behind has detail: |sharp - blurred| (arithmetic composite both ways, clamped,
        // added), its brightness as a white mask (colour matrix), blurred a lot so it fades in and out smoothly, at
        // the frost's strength; laid over the bent picture before the shape's mask
        let hp_a = dc.CreateEffect(&CLSID_D2D1ArithmeticComposite)?;
        let hp_b = dc.CreateEffect(&CLSID_D2D1ArithmeticComposite)?;
        for (e, c) in [(&hp_a, [0.0f32, 1.0, -1.0, 0.0]), (&hp_b, [0.0f32, -1.0, 1.0, 0.0])] {
            let bytes: Vec<u8> = c.iter().flat_map(|v| v.to_le_bytes()).collect();
            e.SetValue(0, D2D1_PROPERTY_TYPE_VECTOR4, &bytes)?;
            e.SetValue(1, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
            e.SetInput(1, &blurred, true);
        }
        let hp = dc.CreateEffect(&CLSID_D2D1Composite)?;
        hp.SetInputCount(2)?;
        set_enum(&hp, 0, 9)?;
        hp.SetInput(0, &output(&hp_a)?, true);
        hp.SetInput(1, &output(&hp_b)?, true);
        let lum = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
        lum.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &frost_bytes())?;
        set_enum(&lum, 1, 1)?;
        lum.SetValue(2, D2D1_PROPERTY_TYPE_BOOL, &1u32.to_le_bytes())?;
        lum.SetInput(0, &output(&hp)?, true);
        let fscale = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
        {
            let mut mx = [0f32; 20];
            for i in 0..4 {
                mx[i * 4 + i] = FROST;
            }
            let bytes: Vec<u8> = mx.iter().flat_map(|v| v.to_le_bytes()).collect();
            fscale.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &bytes)?;
        }
        set_enum(&fscale, 1, 1)?;
        // (the frost's soft mask is worked out at half the detail, then brought back to size)
        // (p613: always, not only in lighter mode: it is blurred so much that nothing of the full detail is left to see)
        let half: Vec<u8> = [0.5f32, 0.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        let fdown = dc.CreateEffect(&CLSID_D2D1Scale)?;
        fdown.SetValue(0, D2D1_PROPERTY_TYPE_VECTOR2, &half)?;
        set_enum(&fdown, 2, 3)?;
        set_enum(&fdown, 3, 1)?;
        fdown.SetInput(0, &output(&lum)?, true);
        let dblur_lo = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
        set_f32(&dblur_lo, 0, FROST_SOFT * 0.5)?;
        set_enum(&dblur_lo, 1, 0)?;
        set_enum(&dblur_lo, 2, 1)?;
        dblur_lo.SetInput(0, &output(&fdown)?, true);
        let two: Vec<u8> = [2.0f32, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let fup = dc.CreateEffect(&CLSID_D2D1Scale)?;
        fup.SetValue(0, D2D1_PROPERTY_TYPE_VECTOR2, &two)?;
        set_enum(&fup, 2, 1)?;
        set_enum(&fup, 3, 1)?;
        fup.SetInput(0, &output(&dblur_lo)?, true);
        fscale.SetInput(0, &output(&fup)?, true);
        let frost_img = output(&fscale)?;

        // Apple's Liquid Glass: the blurred picture is made richer in colour (saturation x1.3) before it is bent
        let sat = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
        {
            let (s, lr, lg, lb) = (1.3f32, 0.2126f32, 0.7152f32, 0.0722f32);
            let mx: [f32; 20] = [
                lr * (1.0 - s) + s,
                lr * (1.0 - s),
                lr * (1.0 - s),
                0.0,
                lg * (1.0 - s),
                lg * (1.0 - s) + s,
                lg * (1.0 - s),
                0.0,
                lb * (1.0 - s),
                lb * (1.0 - s),
                lb * (1.0 - s) + s,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ];
            let bytes: Vec<u8> = mx.iter().flat_map(|v| v.to_le_bytes()).collect();
            sat.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &bytes)?;
        }
        set_enum(&sat, 1, 2)?;
        sat.SetInput(0, &blurred, true);
        // (p560: the one-pass shader works out the colour itself, from the picture before it)
        let plain_blur = blurred.clone();
        let blurred = output(&sat)?;
        let sum = dc.CreateEffect(&CLSID_D2D1Composite)?;
        sum.SetInputCount(3)?;
        set_enum(&sum, 0, 9)?;
        let mut bends: Vec<ID2D1Effect> = Vec::with_capacity(3);
        for ch in 0..3usize {
            let b = dc.CreateEffect(&CLSID_D2D1DisplacementMap)?;
            set_enum(&b, 1, 0)?;
            set_enum(&b, 2, 1)?;
            b.SetInput(0, &blurred, true);
            // rows are what comes in (red, green, blue, alpha, a constant), columns what goes out
            let mut mx = [0f32; 20];
            mx[ch * 4 + ch] = 1.0;
            mx[3 * 4 + 3] = 1.0 / 3.0;
            let bytes: Vec<u8> = mx.iter().flat_map(|v| v.to_le_bytes()).collect();
            let pick = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
            pick.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &bytes)?;
            set_enum(&pick, 1, 2)?;
            pick.SetInput(0, &output(&b)?, true);
            sum.SetInput(ch as u32, &output(&pick)?, true);
            bends.push(b);
        }
        let bends: [ID2D1Effect; 3] = bends.try_into().map_err(|_| fail())?;
        // (lighter mode: the first bend alone, all three colours together)
        let (sum_img, bend0_img) = (output(&sum)?, output(&bends[0])?);
        let fade = dc.CreateEffect(&CLSID_D2D1AlphaMask)?;
        let frosted = dc.CreateEffect(&CLSID_D2D1Composite)?;
        frosted.SetInputCount(2)?;
        frosted.SetInput(0, &output(&sum)?, true);
        frosted.SetInput(1, &frost_img, true);
        let frosted_img = output(&frosted)?;
        fade.SetInput(0, &frosted_img, true);
        let out = output(&fade)?;
        // (the one-pass shader: the same picture from one small program on the graphics card, when this PC can make it)
        let one = crate::glassfx::make(&d2d, &dc).and_then(|fx| {
            fx.SetInput(0, &plain_blur, true);
            fx.SetInput(2, &frost_img, true);
            output(&fx).ok().map(|o| (fx, o))
        });
        let lens = one.is_some().then(|| LensFx::new(&d2d, &dc)).flatten();
        LENS_OK.store(lens.is_some(), std::sync::atomic::Ordering::Relaxed);
        // p560: an empty picture, for glass without the frost (its whole making is skipped)
        let no_frost: ID2D1Image = dc
            .CreateBitmap(
                D2D_SIZE_U { width: 1, height: 1 },
                Some([0u8; 4].as_ptr() as *const _),
                4,
                &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE),
            )?
            .cast()?;
        let mid = Middle::new(&dc)?;
        // an empty first frame, so nothing old shows before the first capture
        let buf: IDXGISurface = swapchain.GetBuffer(0)?;
        let target = dc.CreateBitmapFromDxgiSurface(
            &buf,
            Some(&props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)),
        )?;
        dc.SetTarget(&target);
        dc.BeginDraw();
        dc.Clear(Some(&CLEAR));
        let drawn = dc.EndDraw(None, None);
        dc.SetTarget(None);
        drawn?;
        let _ = swapchain.Present(0, DXGI_PRESENT_DO_NOT_WAIT);
        with(|s| {
            s.gpu = Some(Gpu {
                _item: item,
                pool: pool.clone(),
                session: session.clone(),
                swapchain,
                dc,
                blur,
                sat: sat.clone(),
                blur_light,
                blur_fade,
                bends,
                fade,
                frosted,
                sum_img,
                bend0_img,
                lite: Cell::new(false),
                hp_a,
                hp_b,
                out,
                one,
                lens,
                frost_img,
                no_frost,
                frost_in: Cell::new((true, false)),
                mid,
                origin: (m.left, m.top),
                target,
                shot: RefCell::new(None),
                shot_at: Cell::new((i64::MAX, i64::MAX)),
                last: Cell::new(0),
                blur_img,
                mixed_img: plain_blur,
                fades: Cell::new(true),
                told: Cell::new(None),
                two: Cell::new(false),
                held: RefCell::new(None),
                spare: RefCell::new(None),
                read: RefCell::new(None),
            })
        });
        redraw_all();
        let began = (|| -> Result<()> {
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(|_, _| {
                on_frame();
                Ok(())
            }))?;
            // p556: the window by window way: the screen itself is not filmed, and Notch-Land's windows stay in screen pictures
            if see_through_on() {
                st_start(&device, ((m.right - m.left).max(1) as u32, (m.bottom - m.top).max(1) as u32));
                // (the screen's own capture is never started: its buffer is made as small as it can be)
                let _ = pool.Recreate(
                    &device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    1,
                    windows::Graphics::SizeInt32 { Width: 1, Height: 1 },
                );
                exclude_own(false);
                widget_affinity(false);
                return Ok(());
            }
            // Notch-Land's own windows are left out of the picture (else the glass would see itself)
            exclude_own(true);
            session.StartCapture()
        })();
        if let Err(e) = began {
            let _ = with(|s| s.gpu.take());
            let _ = session.Close();
            let _ = pool.Close();
            exclude_own(false);
            return Err(e);
        }
        ORIGIN.with(|o| o.set((m.left, m.top)));
        UNUSED.with(|u| u.set(None));
        TIMER.with(|t| t.set(SetTimer(None, 0, CHECK_MS, Some(check))));
        Ok(surface)
    }
}

/// Windows reports which parts of the screen changed in each new picture (Windows 11 24H2 and later).
static DIRTY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The parts of the screen the glass was last drawn from (full pixels of the picture: left, top, right, bottom).
static AREAS: Mutex<Vec<(f32, f32, f32, f32)>> = Mutex::new(Vec::new());

/// Nothing behind any piece of glass changed in this picture, so drawing it again would come out exactly the same.
/// Anything unsure (no report, an empty report, no glass drawn yet) counts as changed.
fn nothing_behind(frame: &Direct3D11CaptureFrame) -> bool {
    if !DIRTY_OK.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let Ok(list) = frame.DirtyRegions() else { return false };
    let n = list.Size().unwrap_or(0);
    if n == 0 {
        return false;
    }
    let areas = AREAS.lock().unwrap_or_else(|p| p.into_inner());
    if areas.is_empty() {
        return false;
    }
    for i in 0..n {
        let Ok(d) = list.GetAt(i) else { return false };
        // (a few pixels to spare all round)
        let (l, t) = (d.X as f32 - 4.0, d.Y as f32 - 4.0);
        let (r, b) = ((d.X + d.Width) as f32 + 4.0, (d.Y + d.Height) as f32 + 4.0);
        if areas.iter().any(|a| l < a.2 && r > a.0 && t < a.3 && b > a.1) {
            return false;
        }
    }
    true
}

/// A new frame (on Windows' capture thread): the picture under each piece of glass, bent, into the live picture.
fn on_frame() {
    let mut g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = g.as_mut() else { return };
    // (glass that changed since it was last drawn is always drawn again)
    let changed = !PENDING.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
        || DIRTY.load(std::sync::atomic::Ordering::Relaxed)
        || REDO.load(std::sync::atomic::Ordering::Relaxed);
    apply_pending(s);
    let Shared { gpu, pieces } = s;
    let Some(gpu) = gpu.as_ref() else { return };
    let Ok(frame) = gpu.pool.TryGetNextFrame() else { return };
    // (which parts of the screen changed, for the next drawing)
    note_seen(&frame);
    let now = clock_ms();
    LAST_PIC.store(now, std::sync::atomic::Ordering::Relaxed);
    let full = quiet() && now.saturating_sub(LAST_FULL.load(std::sync::atomic::Ordering::Relaxed)) >= QUIET_FULL_MS;
    if full {
        LAST_FULL.store(now, std::sync::atomic::Ordering::Relaxed);
        redraw_all();
    }
    // (nothing new behind the glass: it stays as it is; the picture is kept for the next redraw)
    if !changed && !full && nothing_behind(&frame) {
        let _ = gpu.take_shot(&frame);
        gpu.done_with(frame);
        gpu.fit_buffers();
        paced(false);
        return;
    }
    // (with many pieces of glass, such as the Control Center open, a new picture of the screen is used at most 40 times a
    // second: what is behind them rarely changes that fast, and drawing every piece for each picture kept the graphics
    // card busy while the launcher, the notch or the dock moved; glass that moves is still drawn at once)
    let since = clock_ms().saturating_sub(LAST_FRAME.load(std::sync::atomic::Ordering::Relaxed));
    let busy = if crate::pacer::full_power() { pieces.len() > 8 && since < 25 } else { pieces.len() > 4 && since < 33 };
    // (lighter mode: what moves behind the glass is redrawn about 60 times a second, not at the screen's full rate)
    // (the power saver: about 45 times a second behind still glass)
    let capped = if crate::pacer::full_power() {
        LITE.load(std::sync::atomic::Ordering::Relaxed) && !changed && since < 12
    } else {
        !changed && since < 22
    };
    if busy || capped {
        // (the picture is kept, and drawn a moment later if no newer one comes, so the glass never lags behind)
        let _ = gpu.take_shot(&frame);
        TAIL.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
        *w = true;
        WAKE_CV.notify_one();
    } else {
        LAST_BEGUN.store(clock_ms(), std::sync::atomic::Ordering::Relaxed);
        if let Err(e) = draw(gpu, pieces, Some(&frame)) {
            diag(format_args!("drawing the glass failed: {e}"));
            note_lost(&e);
        }
        LAST_FRAME.store(clock_ms(), std::sync::atomic::Ordering::Relaxed);
        // (a window over a desktop widget changed: nothing of the glass was drawn for it)
        paced(changed || (!full && PAINTED.load(std::sync::atomic::Ordering::Relaxed)));
    }
    gpu.done_with(frame);
    gpu.fit_buffers();
}

/// Windows' clock in the unit the pictures use (100 ns).
fn picture_clock() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut n, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut n);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (i128::from(n) * 10_000_000 / i128::from(f.max(1))) as i64
}

/// p618: a piece of the screen as it was a moment ago, on the graphics card: for another device of this app (`handle`), and
/// its rows for the processor (`rows`: blue, green, red, one unused byte; it waits until the graphics card is done).
#[derive(Clone)]
pub struct Early {
    tex: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub w: u32,
    pub h: u32,
}

// (its device is made for use from more than one thread)
unsafe impl Send for Early {}

impl Early {
    pub fn handle(&self) -> Option<windows::Win32::Foundation::HANDLE> {
        let r: windows::Win32::Graphics::Dxgi::IDXGIResource = self.tex.cast().ok()?;
        unsafe { r.GetSharedHandle() }.ok()
    }

    pub fn rows(&self) -> Option<Vec<u8>> {
        let made = || -> Result<Vec<u8>> {
            unsafe {
                let mut d = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
                self.tex.GetDesc(&mut d);
                let dev = self.tex.GetDevice()?;
                let cpu = readable(&dev, self.w, self.h, d.Format)?;
                dev.GetImmediateContext()?.CopyResource(&cpu, &self.tex);
                rows_of(&cpu, self.w, self.h)
            }
        };
        made().ok()
    }
}

/// p618: the newest picture of the screen that was there already, before a window goes that is being minimized: the part `at`
/// of it (screen pixels). Nothing is waited for and nothing is kept for this between two minimizes: the glass has that
/// picture anyway. `corner`: the screen's. May be called from any thread.
pub fn cut_early(corner: (i32, i32), at: [i32; 4]) -> Option<Early> {
    if see_through_on() {
        return None;
    }
    let before = picture_clock();
    let g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
    let gpu = g.as_ref()?.gpu.as_ref()?;
    if gpu.origin != corner {
        return None;
    }
    let (new, old) = gpu.shot_at.get();
    let (shot, spare) = (gpu.shot.borrow(), gpu.spare.borrow());
    let from = if new <= before { shot.as_ref() } else { spare.as_ref().filter(|_| old <= before) };
    let pic = unsafe { from?.1.GetSurface() }.ok()?.cast().ok()?;
    early_of(gpu, &pic, at)
        .map_err(|e| diag(format_args!("the last picture of the screen could not be copied: {e}")))
        .ok()
}

fn early_of(gpu: &Gpu, pic: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, at: [i32; 4]) -> Result<Early> {
    use windows::Win32::Graphics::Direct3D11::*;
    unsafe {
        let (part, format) = part_of(gpu, pic, at)?;
        let (w, h) = (part.right - part.left, part.bottom - part.top);
        let dev = pic.GetDevice()?;
        let ctx = dev.GetImmediateContext()?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let mut tex = None;
        dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.ok_or_else(fail)?;
        ctx.CopySubresourceRegion(&tex, 0, 0, 0, 0, pic, 0, Some(&part));
        ctx.Flush();
        Ok(Early { tex, w, h })
    }
}

/// Where a part of the screen (screen pixels) lies in a picture of it, and how that picture's points are written.
fn part_of(
    gpu: &Gpu,
    pic: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    at: [i32; 4],
) -> Result<(windows::Win32::Graphics::Direct3D11::D3D11_BOX, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)> {
    let mut d = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
    unsafe { pic.GetDesc(&mut d) };
    let clip = |v: i32, o: i32, most: u32| (v - o).clamp(0, most as i32) as u32;
    let (left, top) = (clip(at[0], gpu.origin.0, d.Width), clip(at[1], gpu.origin.1, d.Height));
    let (right, bottom) = (clip(at[2], gpu.origin.0, d.Width), clip(at[3], gpu.origin.1, d.Height));
    if right <= left || bottom <= top {
        return Err(fail());
    }
    Ok((windows::Win32::Graphics::Direct3D11::D3D11_BOX { left, top, front: 0, right, bottom, back: 1 }, d.Format))
}

/// A picture the processor can read.
fn readable(
    dev: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    w: u32,
    h: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
    use windows::Win32::Graphics::Direct3D11::*;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut cpu = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut cpu)) }?;
    cpu.ok_or_else(fail)
}

/// Its rows, one after the other.
fn rows_of(cpu: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, w: u32, h: u32) -> Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D11::*;
    unsafe {
        let ctx = cpu.GetDevice()?.GetImmediateContext()?;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(cpu, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let row = w as usize * 4;
        let mut px = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            px.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), row));
        }
        ctx.Unmap(cpu, 0);
        Ok(px)
    }
}

/// p613: a picture of the screen was used for the glass, or not: how often they come follows from that.
fn paced(used: bool) {
    let saver = !crate::pacer::full_power();
    let ms = PACE.lock().unwrap_or_else(|p| p.into_inner()).seen(used, clock_ms(), saver);
    pace(ms);
}

/// Where a window is on the screen, if it shows.
fn win_pos(hwnd: isize) -> Option<(i32, i32)> {
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return None;
        }
        let mut wr = RECT::default();
        GetWindowRect(h, &mut wr).ok()?;
        Some((wr.left, wr.top))
    }
}

/// How much a button's lens blurs (hundredths, like the launcher's own blur): only a breath of it.
const BTN_BLUR: i32 = 6;

/// p552: the gaps between the Control Center's buttons (and the clock's widgets): a really light blur (screen pixels), and
/// colours only a touch richer; no tint, no frost, no bend, so it never looks milky.
const GAP_BLUR: f32 = 3.0;
const GAP_SAT: f32 = 1.1;

/// p617: the blur behind the whole Control Center (the same piece as the gaps' blur, with 0x20 in its style): how strong it is
/// under the panel (screen pixels; as Apple's with the slider at 100 %, see `APPLE_BACK`). How far it reaches past the panel (screen
/// pixels) is set by the menu bar, for the screen's scale.
const BACK_BLUR: f32 = 6.5;
static BACK_REACH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Sets how far the Control Center's blur reaches past it (screen pixels).
pub fn set_back_reach(px: f32) {
    BACK_REACH.store(px.clamp(0.0, 999.0).round() as u32, std::sync::atomic::Ordering::Relaxed);
}

/// p633: Apple's shade behind a whole panel: how much light it takes away there.
const BACK_DIM: f32 = 0.11;

/// p617: how much of what is behind it that blur covers, and how much of the light is left in its own picture, `t` of the way in from its
/// outer edge (0) to the panel's edge (1).
/// p633: Apple's, measured on two sharp stills and on a film of its Control Center against the very screen behind them, step by step
/// outwards: under the panel everything is a little out of focus and 0.11 darker, over white, rock and wallpaper alike; the blur is half
/// gone 20 points out and all gone after 48, and the shade goes on further, thinner and thinner, for 120. (Ours was half as blurred, not
/// darkened at all, and reached half as far again: over a white page there was nothing for the buttons to stand out from.)
/// Both in one: 1 - (1 - blur) * light, and what is left for the blurred picture itself: no second blur, and no second layer.
fn back_fade(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let light = 1.0 - BACK_DIM * t.powf(1.45);
    let b = ((t - 0.5625) / 0.4375).clamp(0.0, 1.0);
    let blur = b * b * (3.0 - 2.0 * b);
    let all = 1.0 - (1.0 - blur) * light;
    (all, if all > 0.0 { blur * light / all } else { 0.0 })
}

/// The size a shape's maps are made for (small pixels, and the strength in 50ths), so a growing piece only makes
/// new ones each time it grows by a whole small pixel.
fn map_key(sh: &[f32; 6], style: u8) -> [i32; 6] {
    let style = without_lens(style);
    // (the Glass edge setting: off = only what is under the glass, stretched out to its edges; on = Apple's way, what lies
    // just past the edge, drawn in)
    let out = i32::from(OUTWARD.load(std::sync::atomic::Ordering::Relaxed));
    let fade = 16 * i32::from((style >> 4) & 3);
    // (0x40: the bottom edge stretches what leaves; 0x80: a light blur with a big saturation boost)
    let flags = (if style & 0x40 != 0 { 1 << 21 } else { 0 }) + (if style & 0x80 != 0 { 1 << 22 } else { 0 });
    let style = style & 15;
    let down = if style == 11 { ball_down() } else { DOWN };
    [
        (sh[2] / down).round() as i32,
        (sh[3] / down).round() as i32,
        (sh[4] / down).round() as i32,
        (sh[5] * 50.0).round() as i32,
        // 0 / 1 the usual way (inside / Apple's), 2 Control Center, 3 the orb, 4 / 5 the launcher's own blur;
        // above that, 16 / 32 the results fading down (gently / to a light blur)
        flags
            + (if flags & (1 << 21) != 0 { stretch_q() << 23 } else { 0 })
            + 4096 * (snell_gen() % 256)
            + fade
            + match style {
                // (the Control Center: and how much harder its corners bend, in tenths)
                // (with the setting off it refracts only what is under it, like the rest)
                2 if out == 0 => 0,
                2 => 2 + if flags & (1 << 22) != 0 { 64 * ((corner_extra() * 10.0).round() as i32).min(63) } else { 0 },
                3 => 3,
                4 => 4 + out,
                // a button's lens: its own blur, bent inside the edge
                6 => 6,
                // p604: the glass wave orb's clear ball
                11 => 11,
                // the launcher's own blur, bent like the Control Center (its results and Siri's card)
                7 if out == 0 => 4,
                7 => 7,
                // the Control Center's frosted glass (8: only what is under it; 9: Apple's way)
                // p552: the gaps' light blur (never bent)
                10 => 10,
                8 => 8 + out,
                // (a menu: the same, with a thin edge however long the list is)
                9 => 8 + out + if CLEAR_BEND.load(std::sync::atomic::Ordering::Relaxed) { 64 } else { 0 },
                _ => out,
            },
        // how much the launcher's own blur blurs (in hundredths)
        // (and, above that, the glass's rim width and bend depth: a change makes the maps again)
        (if style == 4 || style == 7 {
            (launcher_blur() * 100.0).round() as i32
        } else if style == 6 {
            BTN_BLUR
        } else if style == 10 && fade != 0 {
            // (p617: how far the Control Center's blur reaches past it)
            BACK_REACH.load(std::sync::atomic::Ordering::Relaxed) as i32
        } else {
            0
        }) + 10_000 * (glass_band().round() as i32)
            + 10_000_000 * ((glass_pull() * 10.0).round() as i32),
    ]
}

/// The glass holds still (Ctrl+Alt+G is taking a picture of the screen with it).
static SHOT_PAUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ctrl+Alt+G: a picture of the whole screen with Notch-Land's glass in it, saved to the Pictures folder (its windows are
/// normally left out of screen pictures, so the glass never sees itself). The glass holds still while it is taken, and the
/// windows are let back into screen pictures for that moment only. Returns where it was saved.
pub fn glass_shot() -> Option<std::path::PathBuf> {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY;
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<(isize, u32)>);
        let mut aff = 0u32;
        if GetWindowDisplayAffinity(h, &mut aff).is_ok() && aff != WDA_NONE.0 {
            v.push((h.0 as isize, aff));
        }
        BOOL(1)
    }
    SHOT_PAUSE.store(true, Relaxed);
    let mut hidden: Vec<(isize, u32)> = Vec::new();
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(&mut hidden as *mut _ as isize));
        for &(h, _) in &hidden {
            let _ = SetWindowDisplayAffinity(HWND(h as *mut _), WDA_NONE);
        }
        // (a moment for the screen to show them)
        std::thread::sleep(std::time::Duration::from_millis(150));
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
    let pic = unsafe { screen_bgra() };
    unsafe {
        for &(h, aff) in &hidden {
            let _ = SetWindowDisplayAffinity(HWND(h as *mut _), WINDOW_DISPLAY_AFFINITY(aff));
        }
    }
    SHOT_PAUSE.store(false, Relaxed);
    redo();
    let (w, h, px) = pic?;
    let dir = std::env::var_os("USERPROFILE")
        .map(|p| std::path::PathBuf::from(p).join("Pictures"))
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let path = dir.join(format!("Dynamic Notch glass {secs}.png"));
    unsafe { crate::snip::png_write(w, h, &px, &path).ok()? };
    crate::log!("glass picture saved: {}", path.display());
    Some(path)
}

/// The whole screen (every monitor) as BGRA pixels.
unsafe fn screen_bgra() -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
    if w < 8 || h < 8 {
        return None;
    }
    let screen = GetDC(None);
    if screen.is_invalid() {
        return None;
    }
    let hdc = CreateCompatibleDC(Some(screen));
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut out = None;
    if let Ok(bmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        if !bits.is_null() {
            let old = SelectObject(hdc, HGDIOBJ(bmp.0));
            if BitBlt(hdc, 0, 0, w, h, Some(screen), x, y, ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0)).is_ok() {
                let len = w as usize * h as usize * 4;
                let mut px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                // (a screen copy has no alpha)
                for q in px.chunks_exact_mut(4) {
                    q[3] = 255;
                }
                out = Some((w as u32, h as u32, px));
            }
            SelectObject(hdc, old);
        }
        let _ = DeleteObject(HGDIOBJ(bmp.0));
    }
    let _ = DeleteDC(hdc);
    ReleaseDC(None, screen);
    out
}

/// p607: the menu bar has a panel or a pop-up open (see `Gpu::two`). The desktop widgets are no longer let into the glass's
/// picture of the screen meanwhile: they were put out of it again a moment later by the app's own check, so whatever lay
/// over them, and sometimes the rest of the glass, flashed.
static PANEL_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The menu bar's panels are open (true) or closed.
pub fn panel_open(on: bool) {
    if PANEL_OPEN.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        redo();
    }
}

/// Settings -> "Liquid glass": off, only the desktop widgets keep their live glass.
static GLASS_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Turns the live glass on or off for everything but the desktop widgets.
pub fn set_glass_all(on: bool) {
    if GLASS_ALL.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        redo();
    }
}

/// The window of `root` may have live glass (everything when "Liquid glass" is on, else only the desktop widgets).
pub fn glass_allowed(root: usize) -> bool {
    GLASS_ALL.load(std::sync::atomic::Ordering::Relaxed)
        || ROOTS.with(|r| r.borrow().get(&root).copied()).is_some_and(is_widget)
}

/// Whether a window is one of the desktop widgets.
fn is_widget(hwnd: isize) -> bool {
    let mut name = [0u16; 40];
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(HWND(hwnd as *mut _), &mut name) }.max(0)
        as usize;
    String::from_utf16_lossy(&name[..n]) == "DynamicNotch.Desk"
}

/// The desktop widgets out of the screen's picture (true) or in it.
fn widget_affinity(exclude: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    let class = windows::core::w!("DynamicNotch.Desk");
    unsafe {
        let mut h = FindWindowExW(None, None, class, windows::core::PCWSTR::null()).ok();
        while let Some(w) = h {
            diag(format_args!("a desktop widget put {} screen copies", if exclude { "out of" } else { "into" }));
            let _ = SetWindowDisplayAffinity(w, if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
            h = FindWindowExW(None, Some(w), class, windows::core::PCWSTR::null()).ok();
        }
    }
}

/// What changed on the screen since the glass was last drawn (full pixels of the picture: left, top, right, bottom), from
/// Windows' own report with each new picture; `None` when it is not known (then all the glass is drawn again).
static SEEN: Mutex<Option<Vec<[f32; 4]>>> = Mutex::new(None);
/// All the glass is drawn again next time (it started, the screen changed size, or a picture failed).
static NEED_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// What the last picture of the glass held (small pixels), so the next one only draws again the glass that changed.
struct Drawn {
    /// each piece: where it is drawn (left, top, right, bottom), its picture of the screen, and its numbers
    pieces: Vec<((usize, usize), [f32; 4], usize, [f32; 19], u32)>,
    /// the settings that change every piece
    looks: [u32; 5],
    /// where the buffer drawn into next differs from the newest picture (`None`: anywhere; it may still hold an older one)
    back: Option<Vec<[f32; 4]>>,
    /// where the picture on the screen differs from the newest one (empty: it is on the screen)
    front: Option<Vec<[f32; 4]>>,
}
static DRAWN: Mutex<Option<Drawn>> = Mutex::new(None);

/// p616: the picture all the glass is drawn in is cleared and drawn once more: nothing is left in it of a shape that is gone.
pub fn afresh() {
    redraw_all();
    moved();
}

/// All the glass is drawn again next time.
fn redraw_all() {
    NEED_FULL.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Notes which parts of the screen a new picture changed (kept until the glass is next drawn).
fn note_seen(frame: &Direct3D11CaptureFrame) {
    let got = (|| -> Option<Vec<[f32; 4]>> {
        if !DIRTY_OK.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let list = frame.DirtyRegions().ok()?;
        let n = list.Size().ok()?;
        if n == 0 {
            return None;
        }
        let mut v = Vec::with_capacity(n as usize);
        for i in 0..n {
            let d = list.GetAt(i).ok()?;
            v.push([d.X as f32, d.Y as f32, (d.X + d.Width) as f32, (d.Y + d.Height) as f32]);
        }
        Some(v)
    })();
    let mut s = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    match (s.as_mut(), got) {
        (Some(all), Some(v)) => {
            all.extend(v);
            // (many small changes: one rectangle round them all)
            if all.len() > 48 {
                let b = all.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, r| join(&a, r));
                all.clear();
                all.push(b);
            }
        }
        _ => *s = None,
    }
}

/// Two rectangles (left, top, right, bottom) overlap.
fn meets(a: &[f32; 4], b: &[f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The rectangle round two rectangles.
fn join(a: &[f32; 4], b: &[f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Rectangles out to whole pixels (and a pixel more all round), inside `whole`, the ones that overlap joined.
fn tidy(v: Vec<[f32; 4]>, whole: &[f32; 4]) -> Vec<[f32; 4]> {
    let v: Vec<[f32; 4]> = v
        .into_iter()
        .map(|r| {
            [
                (r[0] - 1.0).floor().max(whole[0]),
                (r[1] - 1.0).floor().max(whole[1]),
                (r[2] + 1.0).ceil().min(whole[2]),
                (r[3] + 1.0).ceil().min(whole[3]),
            ]
        })
        .filter(|r| r[2] > r[0] && r[3] > r[1])
        .collect();
    merged(v)
}

/// Rectangles that overlap joined, so each part is drawn once.
fn merged(mut v: Vec<[f32; 4]>) -> Vec<[f32; 4]> {
    let mut i = 0;
    while i < v.len() {
        let mut grew = false;
        let mut j = i + 1;
        while j < v.len() {
            if meets(&v[i], &v[j]) {
                let b = v.swap_remove(j);
                v[i] = join(&v[i], &b);
                grew = true;
            } else {
                j += 1;
            }
        }
        i = if grew { 0 } else { i + 1 };
    }
    v
}

/// Both sets of parts (`None`: everything).
fn both(a: &Option<Vec<[f32; 4]>>, b: &Option<Vec<[f32; 4]>>) -> Option<Vec<[f32; 4]>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(merged(a.iter().chain(b.iter()).copied().collect())),
        _ => None,
    }
}

/// One piece of glass as it is drawn this time.
struct Geo {
    pk: (usize, usize),
    /// p616: its blur fades all the way down to a light one (the setting)
    strong: bool,
    /// p633: the launcher's search bar (its lens clears toward the foot)
    bar: bool,
    /// p635: Siri's panel (its blur grows from its edge inwards)
    card: bool,
    /// p636: the Droppy look's
    drop: bool,
    /// the part of the screen its picture covers (full pixels), and that part kept inside the screen
    s0: (f32, f32, f32, f32),
    s1: (f32, f32, f32, f32),
    from: D2D_RECT_F,
    to: D2D_RECT_F,
    /// where it is drawn (small pixels: left, top, right, bottom)
    at: [f32; 4],
    /// p604: how many times smaller than the screen it is drawn
    d: f32,
    crop: usize,
    /// (what it is drawn with, in the order it is taken apart where it is drawn; then: p623, how much of it is mixed in; p624, the grey
    /// it keeps over something dark, and the part of it that is in the picture: small pixels, a width of 0 for all of it)
    nums: [f32; 19],
    /// p558: which time it was put where it is
    gen: u32,
    /// p569: a desktop widget's glass (it lies on the desktop, under every window), and where the piece's own shape is
    /// (small pixels: left, top, right, bottom)
    widget: bool,
    own: [f32; 4],
    /// p607: how round its corners are (small pixels)
    round: f32,
    /// p601: how much it is drawn stretched (1 = as made)
    z: (f32, f32),
    /// p613: the part of its picture that is drawn: where any glass shows (`at` is where that part goes)
    inner: [f32; 4],
}

fn draw(gpu: &Gpu, pieces: &mut HashMap<(usize, usize), Piece>, frame: Option<&Direct3D11CaptureFrame>) -> Result<()> {
    PAINTED.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut r = draw_in(gpu, pieces, frame);
    // p624: glass that has just come and has text behind it blurs a little more, and what is behind it is only known once it was drawn:
    // it is drawn again right away, before it is shown (it came up a moment later, on a panel that was already opening)
    if r.is_ok() && words_new() {
        r = draw_in(gpu, pieces, None);
    }
    // p552: which pieces are on the screen now
    if r.is_ok() {
        let now: Vec<((usize, usize), u32)> = DRAWN
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|d| d.pieces.iter().map(|e| (e.0, e.4)).collect())
            .unwrap_or_default();
        *SHOWN.lock().unwrap_or_else(|p| p.into_inner()) = now;
    }
    // (a picture that failed: all the glass is drawn again next time)
    if r.is_err() {
        redraw_all();
    }
    r
}

/// p627: draws a piece of lens glass into the live picture, for the shape it has right now.
fn draw_lens(dc: &ID2D1DeviceContext, l: &LensFx, g: &Geo, m: &Maps, lite: bool) {
    let [blur, sat, _, _, _, hue, k, rainbow, _, _, veil, tone, _, mix, x, y, w, h, r] = g.nums;
    if l.measure(dc, m.size).is_err() {
        return;
    }
    let half = (w * 0.5, h * 0.5);
    // (0x20 is all of its style that counts here)
    let kind = if g.drop {
        DROP
    } else if g.card {
        0
    } else if g.bar {
        0x30
    } else if g.strong {
        0x20
    } else {
        0x10
    };
    let (lens, reach) = lens_of((x + half.0, y + half.1), half, r, kind);
    let heavy = with_tint(blur * blur_k(), veil);
    let _ = set_f32(&l.heavy, 0, heavy);
    // (p633: a piece with one blur throughout has no use for the other: none is worked out)
    let light = match kind {
        0x30 => LENS_SHARP,
        0x20 => LENS_FOOT_BLUR,
        0 => CARD_MID,
        _ => 0.0,
    };
    let _ = set_f32(&l.light, 0, heavy * light);
    let mut look = look_bytes(sat, hue, k);
    crate::glassfx::veil_look(&mut look, VEIL * veil, tone);
    if g.drop {
        crate::glassfx::lift_look(&mut look, DROP_LIFT);
    }
    crate::glassfx::set_look_on(&l.fx, &look);
    let s = |k: f32| reach * (1.0 + split() * rainbow * k);
    crate::glassfx::set_scales_on(&l.fx, if lite { [s(1.0); 3] } else { [s(0.0), s(1.0), s(2.0)] }, lite, false, false);
    crate::glassfx::set_lens_on(&l.fx, &lens);
    let part = D2D_RECT_F { left: g.inner[0], top: g.inner[1], right: g.inner[2], bottom: g.inner[3] };
    let at = Vector2 { X: g.at[0], Y: g.at[1] };
    unsafe {
        l.heavy.SetInput(0, &m.crop_img, true);
        l.light.SetInput(0, &m.crop_img, true);
        l.fx.SetInput(3, &m.crop_img, true);
        let faint = mix < 0.996;
        if faint {
            let far = 1.0e6;
            let all = D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F { left: -far, top: -far, right: far, bottom: far },
                geometricMask: ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: mix.clamp(0.0, 1.0),
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            dc.PushLayer(&all, None::<&ID2D1Layer>);
        }
        dc.DrawImage(&l.out, Some(&at), Some(&part), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        if faint {
            dc.PopLayer();
        }
    }
}

/// Draws the glass. Only the pieces with something new behind them (or that moved, changed or came) are worked out again;
/// the rest of the live picture is left as it was, so a video behind the dock no longer redraws the menu bar, the widgets and
/// the Control Center with it.
fn draw_in(
    gpu: &Gpu,
    pieces: &mut HashMap<(usize, usize), Piece>,
    frame: Option<&Direct3D11CaptureFrame>,
) -> Result<()> {
    // (Ctrl+Alt+G is taking a picture: the glass holds still)
    if SHOT_PAUSE.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    let dc = &gpu.dc;
    unsafe {
        // (no frame: the last picture of the screen is used again, for glass that changed while the screen stood still)
        if let Some(frame) = frame {
            gpu.take_shot(frame)?;
        }
        let kept = gpu.shot.borrow();
        let Some((_, src)) = kept.as_ref() else { return Ok(()) };
        // what changed on the screen since the glass was last drawn (a picture that comes in later counts for the next time)
        let seen = std::mem::replace(&mut *SEEN.lock().unwrap_or_else(|p| p.into_inner()), Some(Vec::new()));
        let full = NEED_FULL.swap(false, std::sync::atomic::Ordering::Relaxed) || seen.is_none();
        let size = src.GetPixelSize();
        let (fw, fh) = (size.width as f32, size.height as f32);
        // the biggest piece of the looked-at window: the part of the screen it covers
        let probe_hwnd = PROBE_HWND.load(std::sync::atomic::Ordering::Relaxed);
        let mut probe_from: Option<(f32, D2D_RECT_F)> = None;
        // p609: the biggest piece of clear glass of each window: what is behind it decides whether its words are dark
        let mut inky: Vec<(isize, f32, (usize, usize))> = Vec::with_capacity(4);
        // p616: and each button of the Control Center, each widget of the menu bar, for its own words
        let mut tiles: Vec<InkOf> = Vec::new();
        // where each window is (looked up once per window; there are only a few)
        let mut wins: Vec<(isize, Option<(i32, i32)>)> = Vec::with_capacity(4);
        // (where each piece looks, for the next picture's check)
        let mut areas: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(pieces.len());
        let mut geo: Vec<Geo> = Vec::with_capacity(pieces.len());
        let looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let tint = (
            f32::from_bits(TINT_HUE.load(std::sync::atomic::Ordering::Relaxed)),
            f32::from_bits(TINT_K.load(std::sync::atomic::Ordering::Relaxed)),
        );
        let one_on = ONE_PASS.load(std::sync::atomic::Ordering::Relaxed) && gpu.one.is_some();
        // p624: the shapes of the pieces that have just come, all at once (not of those whose window is hidden: they are left out below,
        // and would be worked out again for every picture)
        let mut newly: Vec<[i32; 6]> = Vec::new();
        for p in pieces.values().filter(|p| p.maps.is_none() && !is_lens(p.style)) {
            let known = wins.iter().find(|w| w.0 == p.hwnd).map(|w| w.1);
            let at = known.unwrap_or_else(|| {
                let a = win_pos(p.hwnd);
                wins.push((p.hwnd, a));
                a
            });
            if at.is_some() {
                newly.push(map_key(&p.shape, p.style));
            }
        }
        let fresh = shapes_of(newly.into_iter());
        // first where every piece is (and its shape, made when it changed)
        for (pk, p) in pieces.iter_mut() {
            let at = match wins.iter().find(|w| w.0 == p.hwnd) {
                Some(w) => w.1,
                None => {
                    let a = win_pos(p.hwnd);
                    wins.push((p.hwnd, a));
                    a
                }
            };
            // (its window is hidden: left out)
            let Some((wl, wt)) = at else { continue };
            // p627: the lens glass: only the room for the picture under it, a little larger than it is now (or than it grows to)
            if let (true, Some(_)) = (is_lens(p.style), gpu.lens.as_ref()) {
                let real =
                    if p.cut[2] > 0.0 { p.cut } else { [p.shape[0], p.shape[1], p.shape[2], p.shape[3], p.shape[4]] };
                let whole = if siri_card(p.style) { CARD_BLUR } else { LENS_BLUR };
                let drop = is_drop(p.style);
                let blur = if drop {
                    // (p636: its own, whatever the blur sliders say: it has next to none)
                    let px = f32::from_bits(DROP_SCALE.load(std::sync::atomic::Ordering::Relaxed)) / DOWN;
                    DROP_BLUR * px / blur_k().max(0.05)
                } else {
                    whole * lens_scale() / DOWN * piece_blur(p.hwnd, p.style, pk.1 == 0)
                };
                let (veil, tone) = piece_veil(p, *pk);
                // (p636: over something light the Droppy look's glass is a little darker, for the white words on it)
                if drop && p.op > 0.02 {
                    let area = p.shape[2] * p.shape[3];
                    match inky.iter_mut().find(|i| i.0 == p.hwnd) {
                        Some(i) if i.1 < area => (i.1, i.2) = (area, *pk),
                        Some(_) => {}
                        None => inky.push((p.hwnd, area, *pk)),
                    }
                }
                let room = (3.0 * with_tint(blur * blur_k(), veil)).ceil() + 3.0;
                let need = |i: usize| p.shape[i].max(real[i]) / DOWN + 2.0 * room + 2.0;
                let (nw, nh) = (need(2).min(RULER), need(3).min(RULER));
                let fits = p.maps.as_ref().is_some_and(|m| {
                    let ok = |has: f32, need: f32| has >= need && has <= need + LENS_SPARE;
                    m.lens && ok(m.size.0, nw) && ok(m.size.1, nh)
                });
                if !fits {
                    p.maps = None;
                    p.maps = Some(lens_room(dc, nw, nh)?);
                }
                let Some(m) = p.maps.as_ref() else { continue };
                // (its picture begins on a whole small pixel, so nothing is blurred between two of them)
                let l = (wl as f32 + real[0] - gpu.origin.0 as f32) / DOWN;
                let t = (wt as f32 + real[1] - gpu.origin.1 as f32) / DOWN;
                let (w, h) = (real[2] / DOWN, real[3] / DOWN);
                let (x, y) = ((l - room).floor(), (t - room).floor());
                let (r, b) = ((l + w + room).ceil().min(x + m.size.0), (t + h + room).ceil().min(y + m.size.1));
                let s0 = (x * DOWN, y * DOWN, r * DOWN, b * DOWN);
                let s1 = (s0.0.max(0.0), s0.1.max(0.0), s0.2.min(fw), s0.3.min(fh));
                if s1.2 <= s1.0 || s1.3 <= s1.1 || w < 1.0 || h < 1.0 {
                    continue;
                }
                areas.push(s1);
                let inner = [
                    (l - x - 2.0).floor().max(0.0),
                    (t - y - 2.0).floor().max(0.0),
                    (l + w - x + 2.0).ceil().min(m.size.0),
                    (t + h - y + 2.0).ceil().min(m.size.1),
                ];
                let from = D2D_RECT_F { left: s1.0, top: s1.1, right: s1.2, bottom: s1.3 };
                if p.hwnd == probe_hwnd {
                    let area = (s1.2 - s1.0) * (s1.3 - s1.1);
                    if probe_from.map_or(true, |f| area > f.0) {
                        probe_from = Some((area, from));
                    }
                }
                let (t_hue, t_k, t_sat) = match looks.iter().find(|e| e.0 == p.hwnd) {
                    Some(e) => (e.1[0], e.1[1], e.1[2]),
                    None if drop => (0.0, 0.0, DROP_SAT),
                    None => (tint.0, tint.1, m.sat),
                };
                geo.push(Geo {
                    pk: *pk,
                    drop,
                    strong: p.style & 0x30 == 0x20,
                    bar: p.style & 0x30 == 0x30,
                    card: siri_card(p.style),
                    s0,
                    s1,
                    from,
                    to: D2D_RECT_F {
                        left: (s1.0 - s0.0) / DOWN,
                        top: (s1.1 - s0.1) / DOWN,
                        right: (s1.2 - s0.0) / DOWN,
                        bottom: (s1.3 - s0.1) / DOWN,
                    },
                    at: [x + inner[0], y + inner[1], x + inner[2], y + inner[3]],
                    d: DOWN,
                    z: (1.0, 1.0),
                    inner,
                    crop: m.id,
                    // (the last five: the shape itself, in its picture)
                    nums: [
                        blur,
                        t_sat,
                        0.0,
                        1.0,
                        0.0,
                        t_hue,
                        t_k,
                        if drop { 0.0 } else { m.rainbow },
                        1.0,
                        -1.0,
                        veil,
                        tone,
                        0.0,
                        p.mix,
                        l - x,
                        t - y,
                        w,
                        h,
                        real[4] / DOWN,
                    ],
                    gen: p.gen,
                    widget: false,
                    own: [l, t, l + w, t + h],
                    round: real[4] / DOWN,
                });
                continue;
            }
            let key = map_key(&p.shape, p.style);
            // p601: only zooming: the shape it has, stretched (the exact one is made once it holds still)
            let zoom = p.maps.as_ref().and_then(|m| zoom_of(m, &key, &p.shape, p.style));
            if zoom.is_some() {
                redo();
            }
            // (while it resizes, the shape is kept for 45 ms before it is made again: only the size differs, and making it
            // is costly; the exact shape follows a moment after it settles)
            let recent = zoom.is_some()
                || p.maps.as_ref().is_some_and(|m| {
                    m.key != key && m.key[3..] == key[3..] && m.made.elapsed() < std::time::Duration::from_millis(45)
                });
            if recent {
                redo();
            }
            // (p613: and when the way the glass is drawn changed: each needs its own maps)
            if !recent && p.maps.as_ref().map_or(true, |m| m.key != key || m.map.is_some() != one_on || m.lens) {
                p.maps = None;
                diag(format_args!("a shape was made for {} (style {})", win_kind(p.hwnd), key[4] % 16));
                p.maps = Some(build_maps(dc, key, one_on, &fresh)?);
            }
            let Some(m) = p.maps.as_ref() else { continue };
            // (p622: a button of the Control Center that changes its size: what it has is stretched to it for that moment, so its
            // glass always reaches to its edge)
            let z = zoom.unwrap_or_else(|| {
                let of = |i: usize| (key[i].max(1) as f32 / m.key[i].max(1) as f32).clamp(0.4, 2.5);
                if recent && p.style & 15 == 8 {
                    (of(0), of(1))
                } else {
                    (1.0, 1.0)
                }
            });
            m.zoom.set(z);
            let (mw, mh) = (m.size.0 * z.0, m.size.1 * z.1);
            // the maps' corner in the small picture, centred on the piece
            let cx = (wl as f32 + p.shape[0] + p.shape[2] * 0.5 - gpu.origin.0 as f32) / DOWN;
            let cy = (wt as f32 + p.shape[1] + p.shape[3] * 0.5 - gpu.origin.1 as f32) / DOWN;
            let (x, y) = (cx - mw * 0.5, cy - mh * 0.5);
            // p604: the glass wave orb's ball: full size, in its patch, whole pixels on whole pixels so it stays sharp
            let d = m.down;
            let patch = if d == 1.0 { ball_mid() } else { None };
            let (x, y, at) = match patch {
                Some((bx, by)) => {
                    let (ax, ay) = ((bx - mw * 0.5).floor(), (by - mh * 0.5).floor());
                    let mx = (p.shape[0] + p.shape[2] * 0.5).round() + (wl - gpu.origin.0) as f32;
                    let my = (p.shape[1] + p.shape[3] * 0.5).round() + (wt - gpu.origin.1) as f32;
                    (mx - bx + ax, my - by + ay, [ax, ay, ax + mw, ay + mh])
                }
                None => (x, y, [x, y, x + mw, y + mh]),
            };
            // the part of the screen it covers, kept inside the frame (what lies past the screen's edge stays clear)
            let s0 = (x * d, y * d, (x + mw) * d, (y + mh) * d);
            let s1 = (s0.0.max(0.0), s0.1.max(0.0), s0.2.min(fw), s0.3.min(fh));
            if s1.2 <= s1.0 || s1.3 <= s1.1 {
                continue;
            }
            areas.push(s1);
            // p613: only the part where any glass shows is drawn (a small round button's picture is mostly the room round it)
            let n = m.inner;
            let at = [at[0] + n[0] * z.0, at[1] + n[1] * z.1, at[0] + n[2] * z.0, at[1] + n[3] * z.1];
            let from = D2D_RECT_F { left: s1.0, top: s1.1, right: s1.2, bottom: s1.3 };
            let to = D2D_RECT_F {
                left: (s1.0 - s0.0) / (d * z.0),
                top: (s1.1 - s0.1) / (d * z.1),
                right: (s1.2 - s0.0) / (d * z.0),
                bottom: (s1.3 - s0.1) / (d * z.1),
            };
            let frost = f32::from(u8::from(frost_on(p.style)));
            let (veil, tone) = piece_veil(p, *pk);
            // (p610: every window with glass that carries words is looked at)
            if words_on(p.style) && p.op > 0.02 {
                let area = p.shape[2] * p.shape[3];
                match inky.iter_mut().find(|i| i.0 == p.hwnd) {
                    Some(i) if i.1 < area => (i.1, i.2) = (area, *pk),
                    Some(_) => {}
                    None => inky.push((p.hwnd, area, *pk)),
                }
                if has_words_of_its_own(p, *pk) {
                    let s = p.shape;
                    tiles.push((p.hwnd, Some(pk.1), *pk, [s[0], s[1], s[2], s[3]]));
                }
            }
            // (a piece with a look of its own: its tint and saturation; else the settings')
            let (t_hue, t_k, t_sat) = match looks.iter().find(|e| e.0 == p.hwnd) {
                Some(e) => (e.1[0], e.1[1], e.1[2]),
                None => (tint.0, tint.1, m.sat),
            };
            // p552: the gaps' blur has no tint
            let (t_k, t_sat) = if p.style & 15 == 10 { (0.0, m.sat) } else { (t_k, t_sat) };
            if p.hwnd == probe_hwnd {
                let area = (s1.2 - s1.0) * (s1.3 - s1.1);
                if probe_from.map_or(true, |f| area > f.0) {
                    probe_from = Some((area, from));
                }
            }
            geo.push(Geo {
                pk: *pk,
                drop: false,
                strong: p.style & 0x20 != 0,
                bar: false,
                card: false,
                s0,
                s1,
                from,
                to,
                at,
                d,
                z,
                inner: n,
                crop: m.id,
                nums: [
                    m.blur * piece_blur(p.hwnd, p.style, pk.1 == 0),
                    t_sat,
                    m.scale,
                    p.op,
                    frost,
                    t_hue,
                    t_k,
                    m.rainbow,
                    words_blur(p, *pk),
                    words_range(p, *pk),
                    veil,
                    tone,
                    grey_in(p, *pk),
                    p.mix,
                    (wl as f32 + p.cut[0] - gpu.origin.0 as f32) / DOWN,
                    (wt as f32 + p.cut[1] - gpu.origin.1 as f32) / DOWN,
                    p.cut[2] / DOWN,
                    p.cut[3] / DOWN,
                    p.cut[4] / DOWN,
                ],
                gen: p.gen,
                widget: is_widget(p.hwnd),
                own: [
                    (wl as f32 + p.shape[0] - gpu.origin.0 as f32) / DOWN,
                    (wt as f32 + p.shape[1] - gpu.origin.1 as f32) / DOWN,
                    (wl as f32 + p.shape[0] + p.shape[2] - gpu.origin.0 as f32) / DOWN,
                    (wt as f32 + p.shape[1] + p.shape[3] - gpu.origin.1 as f32) / DOWN,
                ],
                round: p.shape[4] / DOWN,
            });
        }
        *AREAS.lock().unwrap_or_else(|p| p.into_inner()) = areas;
        if let Some(l) = gpu.lens.as_ref().filter(|_| !pieces.values().any(|p| p.style & 15 == LENS)) {
            l.rest();
        }
        let mut drawn = DRAWN.lock().unwrap_or_else(|p| p.into_inner());
        if geo.is_empty() {
            // (no glass shows: all of it is drawn again when some comes back)
            *drawn = None;
            redraw_all();
            words_due(|_| None);
            *gpu.read.borrow_mut() = None;
            return Ok(());
        }
        // p569: the widgets' glass first (it lies on the desktop, under every window)
        geo.sort_by_key(|g| (!g.widget, g.pk));
        // p569: a widget's glass shows only the desktop: the windows of other apps (frame pixels), looked up only when a
        // widget's glass is drawn again, and whether one lies over a widget or the margin its glass bends in from
        let over: std::cell::OnceCell<Vec<[f32; 4]>> = std::cell::OnceCell::new();
        let covered = |g: &Geo| {
            g.widget && {
                let s = [g.s1.0, g.s1.1, g.s1.2, g.s1.3];
                over.get_or_init(|| foreign_rects(gpu.origin)).iter().any(|r| meets(r, &s))
            }
        };
        // (the macOS 26 look keeps its three bends, the rainbow, in lighter mode too)
        // (the power saver: one bend; the macOS 26 rim draws its rainbow itself)
        let lite = LITE.load(std::sync::atomic::Ordering::Relaxed)
            && !(TAHOE.load(std::sync::atomic::Ordering::Relaxed) && crate::pacer::full_power());
        let set = [
            blur_k().to_bits() ^ group_sig(),
            split().to_bits(),
            u32::from(lite),
            u32::from(one_on),
            u32::from(MATERIALIZE.load(std::sync::atomic::Ordering::Relaxed)),
        ];
        let last = drawn.take();
        let full = full || last.as_ref().map_or(true, |l| l.looks != set);
        let tsize = gpu.target.GetPixelSize();
        let whole = [0.0, 0.0, tsize.width as f32, tsize.height as f32];
        // which pieces are worked out again, and the parts of the live picture that change
        let mut hit = vec![full; geo.len()];
        let mut change: Vec<[f32; 4]> = Vec::new();
        if let (false, Some(l)) = (full, last.as_ref()) {
            let seen = seen.as_deref().unwrap_or(&[]);
            for (i, g) in geo.iter().enumerate() {
                let before = l.pieces.iter().find(|e| e.0 == g.pk);
                // (p604: the ball's patch stays where it is: whether the ball moved is asked of the screen it covers)
                let still = g.d == DOWN
                    || pieces
                        .get(&g.pk)
                        .and_then(|p| p.maps.as_ref())
                        .is_some_and(|m| m.wall_at.get() == [g.s0.0, g.s0.1, g.s0.2, g.s0.3]);
                let same =
                    still && before.is_some_and(|e| e.1 == g.at && e.2 == g.crop && e.3 == g.nums && e.4 == g.gen);
                // (a few pixels to spare all round)
                let behind = seen
                    .iter()
                    .any(|d| d[0] - 4.0 < g.s1.2 && d[2] + 4.0 > g.s1.0 && d[1] - 4.0 < g.s1.3 && d[3] + 4.0 > g.s1.1);
                // p569: what changes on a window over a widget is none of the widget's glass's business
                let behind = behind && !covered(g);
                if !same || behind {
                    hit[i] = true;
                    change.push(g.at);
                    // (it moved: where it was is drawn again too)
                    if let Some(e) = before.filter(|e| e.1 != g.at) {
                        change.push(e.1);
                    }
                }
            }
            // (glass that went away: its place is cleared)
            for e in &l.pieces {
                if !geo.iter().any(|g| g.pk == e.0) {
                    change.push(e.1);
                }
            }
        }
        // what changes (`None`: everything), and from that what is drawn into the buffer and what is shown again
        let change = if full { None } else { Some(tidy(change, &whole)) };
        let (back, front) = match &last {
            Some(l) if !full => (l.back.clone(), l.front.clone()),
            _ => (None, None),
        };
        let paint = change.as_ref().map_or(true, |c| !c.is_empty());
        let show = paint || front.as_ref().map_or(true, |f| !f.is_empty());
        // twice a second: the screen behind the looked-at glass, shrunk to 4 x 4 (read after this frame)
        let due = PROBE_AT.with(|t| t.get().map_or(true, |a| a.elapsed().as_millis() >= 500));
        // p609: which windows' glass is looked at now: new glass at once, else twice a second and only if something changed
        // behind it (so a screen that stands still costs nothing)
        let now: Vec<InkOf> = inky.iter().map(|i| (i.0, None, i.2, [0.0; 4])).chain(tiles).collect();
        let looked = ink_due(
            &now,
            |pk| geo.iter().zip(&hit).any(|(g, h)| *h && g.pk == pk),
            |pk| geo.iter().find(|g| g.pk == pk).map_or(0.0, |g| g.nums[12]),
        );
        // p614: which pieces are looked at for text (from the pictures they are made of, once those are drawn)
        let reading = words_due(|pk| geo.iter().zip(&hit).find(|(g, _)| g.pk == pk).map(|(_, h)| *h));
        if gpu.read.borrow().is_some() && WORDS.lock().unwrap_or_else(|p| p.into_inner()).1.is_empty() {
            *gpu.read.borrow_mut() = None;
        }
        // nothing changed behind or in the glass: the live picture stays exactly as it is
        if !show && looked.is_empty() && !(due && probe_from.is_some()) {
            *drawn = last;
            // (words still on their way from one look to the other go on all the same)
            ink_tell();
            read_words(gpu, pieces, &reading);
            words_tell();
            return Ok(());
        }
        // (the buffer still shows an older picture where `back` says: those parts are drawn too)
        let area = both(&change, &back);
        let dirty = both(&change, &front);
        // (only shown again, the picture is already drawn: no drawing pass at all)
        let begin = paint || !looked.is_empty() || (due && probe_from.is_some());
        if begin {
            dc.BeginDraw();
        }
        // the pictures under the pieces that changed (one edge brush per picture, not one per piece)
        let mut edge: Option<(usize, ID2D1BitmapBrush1)> = None;
        for (g, _) in geo.iter().zip(hit.iter()).filter(|(_, h)| **h) {
            let Some(m) = pieces.get(&g.pk).and_then(|p| p.maps.as_ref()) else { continue };
            // p569: a widget's glass shows only the desktop: while a window of another app lies over it (or over the
            // margin it bends in from), it keeps the picture of the wallpaper it last had there
            let s0 = [g.s0.0, g.s0.1, g.s0.2, g.s0.3];
            if g.widget && m.wall_at.get() == s0 && covered(g) {
                continue;
            }
            m.wall_at.set(s0);
            dc.SetTarget(&m.crop);
            dc.Clear(Some(&CLEAR));
            // (past the screen's edge the edge's own pixels carry on: nothing empty is bent in or frosted)
            if g.s1 != g.s0 {
                let props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
                };
                let sid = src.as_raw() as usize;
                if edge.as_ref().map_or(true, |e| e.0 != sid) {
                    edge = dc.CreateBitmapBrush(src, Some(&props), None).ok().map(|b| (sid, b));
                }
                if let Some((_, brush)) = edge.clone() {
                    brush.SetTransform(&windows_numerics::Matrix3x2 {
                        M11: 1.0 / (g.d * g.z.0),
                        M12: 0.0,
                        M21: 0.0,
                        M22: 1.0 / (g.d * g.z.1),
                        M31: -g.s0.0 / (g.d * g.z.0),
                        M32: -g.s0.1 / (g.d * g.z.1),
                    });
                    dc.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: m.size.0, bottom: m.size.1 }, &brush);
                }
            }
            // (exactly half the size: each small pixel the average of four, as good as the costly filter once it is blurred)
            dc.DrawBitmap(src, Some(&g.to), 1.0, D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR, Some(&g.from), None);
            // (p635: and over a menu's the wide veil of all that is there, see `veil`)
            if let Some((share, wide, _)) = crate::glassfx::sheet_veil(g.nums[12]) {
                let px = f32::from_bits(BAR_SCALE.load(std::sync::atomic::Ordering::Relaxed));
                veil(dc, m, share, wide * px / DOWN);
            }
        }
        let probed = match probe_from {
            Some((_, from)) if due && begin => probe_target(dc).inspect(|small| {
                dc.SetTarget(small);
                dc.Clear(Some(&CLEAR));
                let to = D2D_RECT_F { left: 0.0, top: 0.0, right: 4.0, bottom: 4.0 };
                dc.DrawBitmap(src, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&from), None);
            }),
            _ => None,
        };
        // (p609: from the picture the glass itself is made of, so a widget goes by the desktop under it)
        let strip = if looked.is_empty() { None } else { ink_target(dc) };
        if let Some(strip) = &strip {
            dc.SetTarget(strip);
            dc.Clear(Some(&CLEAR));
            for (n, (_, piece, pk, _)) in looked.iter().enumerate() {
                let Some(m) = pieces.get(pk).and_then(|p| p.maps.as_ref()) else { continue };
                let y = n as f32 * 4.0;
                let to = D2D_RECT_F { left: 0.0, top: y, right: 4.0, bottom: y + 4.0 };
                // (a small button: only what is under it, not the room round it)
                let n = m.inner;
                let from = D2D_RECT_F { left: n[0], top: n[1], right: n[2], bottom: n[3] };
                let from = piece.is_some().then_some(&from as *const _);
                dc.DrawBitmap(&m.crop, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, from, None);
            }
        }
        if paint {
            PAINTED.store(true, std::sync::atomic::Ordering::Relaxed);
            dc.SetTarget(&gpu.target);
            if gpu.lite.get() != lite {
                gpu.frosted.SetInput(0, if lite { &gpu.bend0_img } else { &gpu.sum_img }, true);
                gpu.lite.set(lite);
            }
            let single = geo.len() == 1;
            let job = |g: &Geo| {
                let Some(m) = pieces.get(&g.pk).and_then(|p| p.maps.as_ref()) else { return };
                if let (true, Some(l)) = (m.lens, gpu.lens.as_ref()) {
                    draw_lens(dc, l, g, m, lite);
                    return;
                }
                let [m_blur, m_sat, m_scale, m_op, m_frost, m_hue, m_k, m_rainbow, m_more, m_ink, m_veil, m_tone, m_grey, m_mix, cut @ ..] =
                    g.nums;
                let want = m_frost > 0.5;
                // p615: text behind it: its middle blurs a little more
                let mid = if m_more > 1.001 { m.middle(dc) } else { None };
                let mk = mat_factor(m_op);
                let one = gpu.one.as_ref().filter(|_| one_on);
                // (everything the numbers below are made of, so the effects are only told when something of it changed)
                let ways = [
                    lite.into(),
                    one_on.into(),
                    blur_k().to_bits(),
                    split().to_bits(),
                    mk.to_bits(),
                    u32::from(g.strong) + 2 * u32::from(m.shade),
                ];
                let tell = Some((g.nums, ways));
                if gpu.told.get() != tell {
                    gpu.told.set(tell);
                    // (p622: more of it with the Liquid Glass slider toward tinted)
                    let blur = with_tint(m_blur * blur_k(), m_veil);
                    let _ = set_f32(&gpu.blur, 0, blur);
                    // (the blur a fading piece ends with at its foot)
                    let _ = set_f32(&gpu.blur_light, 0, foot_blur(blur, g.strong));
                    let mut look = look_bytes(m_sat, m_hue, m_k);
                    // p627: Apple's grey first, then the slider's tint over it
                    // (p628: as much of it as this window has; p633: and as light as it is there)
                    let grey = m_grey > 0.0;
                    let tint = |g: (f32, f32)| {
                        let own = if grey { (m_grey, crate::glassfx::grey_tone(m_grey)) } else { (0.0, g.1) };
                        crate::glassfx::both_tints(own, (VEIL * m_veil, m_tone))
                    };
                    if one.is_none() {
                        // (without the one-pass shader the tint is part of the colour; p629: the same one)
                        // (p633: and the shade behind a panel, without its far end)
                        let (a, t) = if m.shade { (BACK_DIM, 0.0) } else { tint(crate::glassfx::GREY) };
                        crate::glassfx::veil_plain(&mut look, a, t);
                    }
                    if mid.is_some() {
                        let _ = set_f32(&gpu.mid.blur, 0, blur * m_more);
                        let _ = gpu.mid.sat.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &look);
                    }
                    let s = |k: f32| m_scale * mk * (1.0 + split() * m_rainbow * k);
                    if let Some((fx, _)) = one {
                        // p560: the one-pass shader works out the colour itself; the same three bends, or the one
                        // (p620: and moves its range where the words on it could not be read)
                        if m_ink >= 0.0 {
                            crate::glassfx::shift_look(&mut look, m_ink);
                        }
                        let (a, t) = tint(crate::glassfx::GREY);
                        if grey {
                            crate::glassfx::grey_look(&mut look, a, t);
                            // (p634: a dark menu never gets lighter than its white words can be read on; p635: along Apple's own curve)
                            if m_grey == crate::glassfx::SHEET_DARK.0 {
                                crate::glassfx::dark_look(&mut look);
                            }
                        } else {
                            crate::glassfx::veil_look(&mut look, a, t);
                        }
                        crate::glassfx::set_look_on(fx, &look);
                        let reach = if lite { [s(1.0); 3] } else { [s(0.0), s(1.0), s(2.0)] };
                        let reach = if m.shade { [0.0; 3] } else { reach };
                        crate::glassfx::set_scales_on(fx, reach, lite || m.shade, want || mid.is_some(), m.shade);
                    } else {
                        let _ = gpu.sat.SetValue(0, D2D1_PROPERTY_TYPE_MATRIX_5X4, &look);
                        for (ch, b) in gpu.bends.iter().enumerate() {
                            // (lighter mode: the one bend takes the middle colour's strength)
                            let _ = set_f32(b, 0, s(if lite && ch == 0 { 1.0 } else { ch as f32 }));
                        }
                    }
                }
                // p560: glass without the frost skips its whole making (it came out empty)
                if gpu.frost_in.get() != (want, mid.is_some()) {
                    let src = if want { &gpu.frost_img } else { &gpu.no_frost };
                    // (p615: the middle under the frost, both over the bent picture)
                    let src = if mid.is_some() {
                        gpu.mid.over.SetInput(1, src, true);
                        &gpu.mid.img
                    } else {
                        src
                    };
                    gpu.frosted.SetInput(1, src, true);
                    if let Some((fx, _)) = gpu.one.as_ref() {
                        fx.SetInput(2, src, true);
                    }
                    gpu.frost_in.set((want, mid.is_some()));
                }
                if let Some(mask) = &mid {
                    gpu.mid.blur.SetInput(0, &m.crop_img, true);
                    gpu.mid.cut.SetInput(1, mask, true);
                }
                // p613: a piece that does not fade shows the strong blur alone: the light one under it (two more passes over the
                // whole piece, and two to lay them together) was covered completely
                let fades = m.grad.is_some();
                if gpu.fades.get() != fades {
                    let src = if fades { &gpu.mixed_img } else { &gpu.blur_img };
                    gpu.hp_a.SetInput(1, src, true);
                    gpu.hp_b.SetInput(1, src, true);
                    gpu.sat.SetInput(0, src, true);
                    if let Some((fx, _)) = gpu.one.as_ref() {
                        fx.SetInput(0, src, true);
                    }
                    gpu.fades.set(fades);
                }
                // the same single piece as last frame: the effects are already set up for it
                if !(single && gpu.last.get() == g.crop) {
                    gpu.blur.SetInput(0, &m.crop_img, true);
                    gpu.hp_a.SetInput(0, &m.crop_img, true);
                    gpu.hp_b.SetInput(0, &m.crop_img, true);
                    if let Some(grad) = &m.grad {
                        gpu.blur_light.SetInput(0, &m.crop_img, true);
                        gpu.blur_fade.SetInput(1, grad, true);
                    }
                    if let Some((disp, mask)) = &m.apart {
                        for b in gpu.bends.iter() {
                            b.SetInput(1, disp, true);
                        }
                        gpu.fade.SetInput(1, mask, true);
                    }
                    if let (Some((fx, _)), Some(map)) = (gpu.one.as_ref(), &m.map) {
                        fx.SetInput(1, map, true);
                    }
                    gpu.last.set(if single { g.crop } else { 0 });
                }
                let img = match one {
                    Some((_, o)) => o,
                    None => &gpu.out,
                };
                // p613: only the part where any glass shows; Direct2D then blurs only what that part needs, too
                let part = D2D_RECT_F { left: g.inner[0], top: g.inner[1], right: g.inner[2], bottom: g.inner[3] };
                let (lin, over) = (D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                // p623: a piece coming or going in front of another (see `place_mixed`)
                // (p624: or growing over the others: only what it covers now)
                let part_of = (cut[2] > 0.0).then_some(cut);
                let faint = m_mix < 0.996 || part_of.is_some();
                if faint {
                    let far = 1.0e6;
                    let mask = part_of.and_then(|[x, y, w, h, r]| {
                        let rect = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
                        let f = dc.GetFactory().ok()?;
                        let g = f
                            .CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect, radiusX: r, radiusY: r })
                            .ok()?;
                        g.cast::<ID2D1Geometry>().ok()
                    });
                    let all = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F { left: -far, top: -far, right: far, bottom: far },
                        geometricMask: ManuallyDrop::new(mask.clone()),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: windows_numerics::Matrix3x2::identity(),
                        opacity: m_mix.clamp(0.0, 1.0),
                        opacityBrush: ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    dc.PushLayer(&all, None::<&ID2D1Layer>);
                    // (its reference to the shape is let go again)
                    let D2D1_LAYER_PARAMETERS1 { geometricMask, .. } = all;
                    drop(ManuallyDrop::into_inner(geometricMask));
                }
                if g.z == (1.0, 1.0) {
                    let at = Vector2 { X: g.at[0], Y: g.at[1] };
                    dc.DrawImage(img, Some(&at), Some(&part), lin, over);
                } else {
                    // p601: zooming: the glass as made, stretched to where the piece is now
                    let m = |a: f32, d: f32, x: f32, y: f32| windows_numerics::Matrix3x2 {
                        M11: a,
                        M12: 0.0,
                        M21: 0.0,
                        M22: d,
                        M31: x,
                        M32: y,
                    };
                    dc.SetTransform(&m(g.z.0, g.z.1, g.at[0], g.at[1]));
                    dc.DrawImage(img, None, Some(&part), lin, over);
                    dc.SetTransform(&m(1.0, 1.0, 0.0, 0.0));
                }
                if faint {
                    dc.PopLayer();
                }
            };
            // p569: the widgets' glass first, then cleared out of the app's other glass (it lies under every window: the
            // launcher over a window over a widget showed the widget's glass), then the other glass
            let lay = |part: Option<&[f32; 4]>| {
                let near = |g: &Geo| part.map_or(true, |r| meets(&g.at, r));
                geo.iter().filter(|g| g.widget && near(g)).for_each(&job);
                for o in geo.iter().filter(|g| !g.widget && near(g)) {
                    for w in geo.iter().filter(|g| g.widget && near(g)) {
                        let c = [
                            o.own[0].max(w.at[0]),
                            o.own[1].max(w.at[1]),
                            o.own[2].min(w.at[2]),
                            o.own[3].min(w.at[3]),
                        ];
                        if c[0] < c[2] && c[1] < c[3] {
                            // p607: only inside the glass's own round shape (a small pixel in from its edge, which its own
                            // glass covers): the whole rectangle was cleared, and the widget had no glass left under the
                            // corners: they showed black
                            let clip = D2D_RECT_F { left: c[0], top: c[1], right: c[2], bottom: c[3] };
                            let _ = dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                            if let Ok(nothing) = dc.CreateSolidColorBrush(&CLEAR, None) {
                                let shape = D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: o.own[0] + 1.0,
                                        top: o.own[1] + 1.0,
                                        right: o.own[2] - 1.0,
                                        bottom: o.own[3] - 1.0,
                                    },
                                    radiusX: o.round,
                                    radiusY: o.round,
                                };
                                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                                dc.FillRoundedRectangle(&shape, &nothing);
                                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                            }
                            let _ = dc.PopAxisAlignedClip();
                        }
                    }
                }
                geo.iter().filter(|g| !g.widget && near(g)).for_each(&job);
            };
            match &area {
                None => {
                    dc.Clear(Some(&CLEAR));
                    lay(None);
                }
                // (only the parts that change: each cleared and its glass drawn again, the rest of the picture untouched)
                Some(parts) => {
                    for r in parts {
                        let clip = D2D_RECT_F { left: r[0], top: r[1], right: r[2], bottom: r[3] };
                        let _ = dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                        dc.Clear(Some(&CLEAR));
                        lay(Some(r));
                        let _ = dc.PopAxisAlignedClip();
                    }
                }
            }
        }
        if begin {
            let ended = dc.EndDraw(None, None);
            dc.SetTarget(None);
            // (failed: nothing is known of the buffers, so all of it is drawn again)
            ended?;
        }
        if show {
            // (Windows is told which parts changed, so it only puts those on the screen again)
            let shown = match &dirty {
                Some(parts) if !parts.is_empty() => {
                    let rects: Vec<RECT> = parts
                        .iter()
                        .map(|r| RECT { left: r[0] as i32, top: r[1] as i32, right: r[2] as i32, bottom: r[3] as i32 })
                        .collect();
                    let params = windows::Win32::Graphics::Dxgi::DXGI_PRESENT_PARAMETERS {
                        DirtyRectsCount: rects.len() as u32,
                        pDirtyRects: rects.as_ptr() as *mut RECT,
                        pScrollRect: std::ptr::null_mut(),
                        pScrollOffset: std::ptr::null_mut(),
                    };
                    let hr = gpu.swapchain.Present1(0, DXGI_PRESENT_DO_NOT_WAIT, &params);
                    // (the graphics card still busy is tried again below; anything else refused: the whole picture)
                    if hr.is_err() && hr.0 as u32 != 0x887A_000A {
                        gpu.swapchain.Present(0, DXGI_PRESENT_DO_NOT_WAIT)
                    } else {
                        hr
                    }
                }
                _ => gpu.swapchain.Present(0, DXGI_PRESENT_DO_NOT_WAIT),
            };
            let pieces_now = if paint {
                geo.iter().map(|g| (g.pk, g.at, g.crop, g.nums, g.gen)).collect()
            } else {
                last.as_ref().map(|l| l.pieces.clone()).unwrap_or_default()
            };
            *drawn = Some(if shown.is_ok() {
                // (the buffer drawn into next is the one that was on the screen)
                Drawn { pieces: pieces_now, looks: set, back: dirty, front: Some(Vec::new()) }
            } else {
                // (not shown yet, the graphics card was busy: the buffer keeps the newest picture, and it is shown in a moment)
                redo();
                Drawn {
                    pieces: pieces_now,
                    looks: set,
                    back: if paint { Some(Vec::new()) } else { back },
                    front: dirty,
                }
            });
        } else {
            *drawn = last;
        }
        if let Some(small) = probed {
            read_probe(&small);
        }
        if let Some(strip) = strip {
            read_inks(&strip, &looked);
        }
        ink_tell();
        read_words(gpu, pieces, &reading);
        words_tell();
        Ok(())
    }
}

/// The maps for a shape: for each small pixel, how far past the rim it looks for its colour, and how much of the
/// bent picture shows (all of it at the rim, fading to none where the band ends, so it melts into Windows' own
/// blur). The edge is shaped like a rounded glass rim seen from above: flat (no bend) where the band starts, curving
/// ever faster toward the edge, so what lies past the rim is squeezed into a thin sliver right at it.
/// How thick a menu's clear glass is at most (screen pixels): its edge band is a third of it, so only a thin edge
/// bends, as on Apple's menus.
const MENU_DEEP: f32 = 18.0;

/// The numbers of a shape's maps, before they become pictures on the graphics card.
struct MapData {
    /// the picture's size (small pixels)
    cw: u32,
    ch: u32,
    /// where each pixel looks (across, down: 0.5 = right under it; p628: none: every one of them right under it), how much of the
    /// glass shows, and how much of the strong blur shows (only where the piece fades down)
    dispf: Vec<f32>,
    mask: Vec<u8>,
    grad: Vec<u8>,
    fades: bool,
    /// p633: `grad` is how much of the light is left instead (the blur behind a whole panel, see `back_fade`)
    shade: bool,
    down: f32,
    blur: f32,
    sat: f32,
    scale: f32,
    rainbow: f32,
    /// p615: how wide the edge is in which it bends (small pixels)
    band: f32,
}

fn map_data(key: [i32; 6]) -> MapData {
    // the results fading down (1 gently, 2 to a light blur), and the style under it
    let fade = (key[4] / 16) % 4;
    let extra = ((key[4] / 64) % 64) as f32 / 10.0;
    let bottom = (key[4] >> 21) & 1 == 1;
    // (how much the bottom stretches: 0 = it refracts like the other edges)
    let sk = ((key[4] >> 23) & 31) as f32 / 20.0;
    let light = (key[4] >> 22) & 1 == 1;
    let k4 = key[4] % 16;
    // p552: the gaps' light blur
    let gap = k4 == 10;
    // p617: the blur behind the whole Control Center: how far in from its outer edge the panel begins (small pixels)
    let back = (gap && fade > 0).then_some(((key[5] % 10_000) as f32 / DOWN).max(1.0));
    // (p617: less of the strong blur at the results' foot, 0.30 before: the bent picture shows more)
    let f_end = if fade >= 2 { 0.0 } else { 0.12 };
    // past the edge (Apple's way) or inside the glass
    let way = if k4 == 0 || k4 == 4 || k4 == 8 { -1.0 } else { 1.0 };
    // the launcher's own blur: the live picture covers the whole piece (its rim still bends as usual)
    // (the light glass brings the app's own blur with it, whatever the piece)
    let cover = k4 >= 4 || light;
    // like Apple's Control Center buttons: the rim turns what it shows round (the top to the right, the bottom to
    // the left) and pulls in what lies past the sides. That is not the same in all four quarters, so it is worked out
    // for every pixel; the other ways are mirrored from one quarter.
    let twist = k4 == 2 || k4 == 7 || k4 == 9;
    // (the Control Center's frosted glass: a medium blur, and only a thin, gentle band at the edge bends)
    let cc = k4 == 8 || k4 == 9;
    // (the clear look: Wacos's refraction on the Control Center's glass)
    // (the clear look: the launcher too, its own blur and bottom stretch kept)
    // (the clear look on every piece of live glass, only the Siri orb keeps its glass ball)
    let clear = k4 != 3 && k4 != 10 && k4 != 11 && CLEAR_BEND.load(std::sync::atomic::Ordering::Relaxed);
    // (the clear look: what lies inside is squeezed in toward the edge, the bend following the glass's curve, so lines lean
    // toward the nearest corner; no twist)
    let way = if clear { -1.0 } else { way };
    let twist = twist && !clear;
    // the Siri orb: a glass ball; the whole disc shows what is behind it upside down
    let orb = k4 == 3 || k4 == 11;
    // p604: the glass wave orb: a clear ball, everything in it upright and hardly blurred
    let ball = k4 == 11;
    // (the rim's curve: Snell's law, from the Glass settings; the old rounded curve until they have been read)
    let lut = *SNELL.lock().unwrap_or_else(|p| p.into_inner());
    let bend = |k: f32| match &lut {
        Some(l) => {
            let x = k.clamp(0.0, 1.0) * 64.0;
            let i = (x as usize).min(63);
            l[i] + (l[i + 1] - l[i]) * (x - i as f32)
        }
        None => 0.5 * k * k + 0.5 * rim(k),
    };
    let (w, h) = (key[0].max(1) as f32, key[1].max(1) as f32);
    let rad = (key[2].max(0) as f32).min(w.min(h) * 0.5);
    let amt = key[3].max(0) as f32 / 50.0;
    // the rim's width (screen pixels) and bend depth, from the settings
    let band_px = ((key[5] / 10_000) % 1000).max(1) as f32;
    let pull_k = (key[5] / 10_000_000).max(1) as f32 / 10.0;
    let band = if way > 0.0 {
        ((w.min(h) * DOWN * BAND_SHARE).min(band_px) / DOWN).max(1.0)
    } else {
        ((w.min(h) * DOWN * STRETCH_SHARE).min(band_px * 1.5) / DOWN).max(1.0)
    };
    // (the launcher: only a thin band at the edge bends, about 10 screen pixels, as in macOS 27)
    let band = if bottom || cc { band.min(22.0 / DOWN).max(1.0) } else { band };
    // (the clear look: how thick the glass is, the piece's shorter side, at most a Control Center button's)
    let deep =
        (w.min(h)).min(f32::from_bits(CLEAR_BAND.load(std::sync::atomic::Ordering::Relaxed)) / DOWN * CLEAR_THICK);
    // (a menu: Apple's thin edge, the same on a long list as on a short one)
    let sheet = clear && cc && (key[4] / 64) % 64 == 1;
    let deep = if sheet { deep.min(MENU_DEEP / DOWN) } else { deep };
    let (edge, curve, far) = if cc && !sheet { (CLEAR_DEPTH, CLEAR_CURVE, CLEAR_REACH) } else { SHEET_EDGE };
    let band = if clear { (deep * edge).max(1.0) } else { band };
    // how much the inside bend stretches (1 = none); the rim then shows what lies (1 - 1/q) of the band inside
    let q = 1.0 + 3.0 * amt * (pull_k / 1.6);
    let q = if bottom || cc { 1.0 + (q - 1.0) * 1.1 } else { q };
    // (the clear look: squeezed hard toward the edge, so lines curve until they run along it)
    let q = if clear { q.max(4.0).min(4.0) } else { q };
    let reach = if ball {
        (w.min(h) * 0.5 * BALL_REACH).max(0.5)
    } else if orb {
        (w.min(h) * 0.5 * 1.9).max(0.5)
    } else if way > 0.0 {
        (amt * band * pull_k).max(0.5)
    } else {
        (band * (1.0 - 1.0 / q)).max(0.5)
    };
    // (and gently: half the bend)
    let reach = if bottom || cc { reach * 1.2 } else { reach };
    // (the clear look: room for the squeeze and its turn)
    // (the clear look: room for the squeeze, its lean and the corners' spread, so none of it is cut off)
    // (exactly as far as the glass looks, so the map holds it)
    let reach = if clear { (deep * far + 1.0) / (WARP_GAIN * 1.35) } else { reach };
    // (the clear look: a plain squeeze, no turn)
    let shear_on = !orb && !twist;
    let gain = if shear_on { WARP_GAIN } else { 1.0 };
    // the range the displacements are stored in (a stronger bend and its turn reach farther than `reach`)
    let rng = if shear_on {
        reach * gain * 1.35
    } else if twist {
        reach * (2.4 + 0.9 * extra)
    } else {
        reach
    };
    // (Apple's Liquid Glass blur by place, in screen pixels: menus, bars and the dock 10, the Control Center 12, the orb
    // and the buttons 8, the launcher's own blur 8 to 15 along its slider)
    let blur_px = if back.is_some() {
        BACK_BLUR
    } else if gap {
        GAP_BLUR
    } else if light && !matches!(k4, 4 | 5 | 7) {
        2.0
    } else if ball {
        BALL_BLUR / ball_down() * DOWN
    } else if cc {
        f32::from_bits(CC_BLUR.load(std::sync::atomic::Ordering::Relaxed))
    } else if orb {
        // p598: the orb's glass ball barely blurs: its lower half is clear glass
        ORB_BLUR * DOWN
    } else if k4 == 6 {
        8.0
    } else if cover {
        // (the launcher's glass blurs strongly and smoothly, as in macOS 27)
        let lb = ((key[5] % 10_000) as f32 / 100.0).clamp(0.0, 1.0);
        // p554: the launcher's light glass blurs half as much (not a bare 2 px), so the glass blur slider shows on it
        let half = if light { 0.5 } else { 1.0 };
        // (4: the same card with the glass edge setting off, see `map_key`)
        if bottom && fade == 0 && matches!(k4, 4 | 7) {
            SIRI_BLUR.0 + (SIRI_BLUR.1 - SIRI_BLUR.0) * lb
        } else {
            half * if bottom { 14.0 + 10.0 * lb } else { 8.0 + 7.0 * lb }
        }
    } else if twist {
        12.0
    } else {
        10.0
    };
    let blur_small = blur_px / DOWN;
    // (the bottom edge's stretch: the inside way's band)
    let sband = ((w.min(h) * DOWN * STRETCH_SHARE).min(band_px * 1.5) / DOWN).max(1.0);
    let rng = if bottom { rng.max(sband) } else { rng };
    // (the clear look only looks inward: no room needed round the piece but for its blur)
    let margin = if clear && !bottom { 2.0 } else { (rng * (1.0 + 2.0 * 0.08) + 2.0).ceil() };
    // a strong blur needs picture round the piece too, or its edges would fade
    // (p604: the glass wave orb's ball looks only inside itself)
    let margin = if ball { 0.0 } else { margin };
    let margin = margin.max((4.5 * blur_small + 2.0).ceil());
    let (cw, ch) = ((w + 2.0 * margin).ceil() as u32, (h + 2.0 * margin).ceil() as u32);
    let n = (cw * ch * 4) as usize;
    // where each pixel looks, in full precision (an 8-bit map would show steps when the pull is strong)
    // (p628: the blur behind a panel looks nowhere but straight down: see `MapData::looks`)
    let mut dispf = vec![0f32; if back.is_some() { 0 } else { n }];
    let mut mask = vec![0u8; n];
    let mut grad = vec![255u8; n];
    let (hx, hy) = (w * 0.5, h * 0.5);
    let enc = |v: f32| -> f32 { (0.5 + v / (2.0 * rng)).clamp(0.0, 1.0) };
    // p593: the piece's corners are Apple's smooth ones, as it is drawn: each reaches `cp` along its edges
    let (cp, cn) = crate::gfx::smooth_corner_shape(rad, hx.min(hy), crate::gfx::SMOOTHING);
    // (p626: the blur behind a whole panel bends nothing: it is only a soft edge, see `back_look`)
    // p628: the clear glass of a button, a tile or a menu is the same in all four quarters: one is worked out, the others are its mirror
    // images (every part of a panel had to be made before it could open)
    let quarter = clear && cover && !orb && !ball && !gap && !bottom && fade == 0;
    let (rows, cols) = match (back.is_some(), quarter) {
        (true, _) => (0, 0),
        (_, true) => (ch.div_ceil(2), cw.div_ceil(2)),
        _ => (ch, cw),
    };
    if let Some(b) = back {
        let far = |i: u32, j: u32| {
            let (px, py) = (i as f32 + 0.5 - margin - hx, j as f32 + 0.5 - margin - hy);
            crate::gfx::smooth_rr_dist(px, py, hx, hy, cp, cn).0
        };
        back_look((cw, ch), far, b, &mut mask, &mut grad);
    }
    for j in 0..rows {
        let py = j as f32 + 0.5 - margin - hy;
        for i in 0..cols {
            let px = i as f32 + 0.5 - margin - hx;
            // signed distance to the rounded rectangle (below 0 inside) and the way out of it
            let (qx, qy) = (px.abs() - hx + rad, py.abs() - hy + rad);
            let (d, nx, ny, _) = crate::gfx::smooth_rr_dist(px, py, hx, hy, cp, cn);
            // (further in than the bend reaches: straight down, and all glass)
            if quarter && -d >= band {
                let o = ((j * cw + i) * 4) as usize;
                dispf[o..o + 4].copy_from_slice(&[0.5, 0.5, 0.0, 1.0]);
                mask[o..o + 4].fill(255);
                continue;
            }
            // (which side this pixel is on: top / bottom, or left / right, and in between at the corners)
            let (rnx, rny) = (nx, ny);
            // LENS_CURVE: inside the glass the bend follows the glass's curve like a lens: it points away from the middle
            // along an ellipse the shape of the piece, so the sides curve too (words and lines bow as they near the ends),
            // not only straight out from the nearest edge
            // (the clear look: straight in from the nearest edge, so it fans round the corners by itself)
            let (nx, ny) = if way < 0.0 && !clear {
                let (ex, ey) = (px / (hx * hx), py / (hy * hy));
                let l = (ex * ex + ey * ey).sqrt().max(1e-6);
                (ex / l, ey / l)
            } else {
                (nx, ny)
            };
            // (the clear look: the bend turns smoothly round each corner, round a curve at least 1.5 bands across, instead
            // of flipping along the corner's diagonal)
            let (nx, ny) = if clear {
                let rr = rad.max(band * 1.5).min(hx.min(hy));
                let (sx, sy) = ((px.abs() - hx + rr).max(0.0), (py.abs() - hy + rr).max(0.0));
                let l = (sx * sx + sy * sy).sqrt();
                if l > 1e-4 {
                    (sx / l * px.signum(), sy / l * py.signum())
                } else {
                    (nx, ny)
                }
            } else {
                (nx, ny)
            };
            let full = deep * far;
            // 1 at the rim, 0 where the band ends
            let k = 1.0 - (-d / band).clamp(0.0, 1.0);
            // half a quarter circle (the rim's rounding, steep at the edge), half a gentle curve (so the bend
            // starts softly well inside the band, like Apple's)
            let pull = if way > 0.0 {
                reach * bend(k)
            } else {
                // inside the glass: what is shown at depth u (0 at the rim, 1 where the band ends) comes from
                // band * (1 - 1/q + u^q / q) inside the rim. It always moves the same way as the screen (nothing
                // folds over or mirrors), joins the flat middle smoothly, and stretches ever more toward the edge,
                // so words moving down stretch out and hang on at the rim before they are gone.
                let u = 1.0 - k;
                if clear {
                    // (the clear look: how far in each pixel looks, the most at the rim; the pull is made 1.6 times
                    // stronger further on, hence / gain)
                    full * clear_pull(-d, band, curve) / gain
                } else {
                    band * ((1.0 - 1.0 / q) + u.powf(q) / q - u)
                }
            };
            let a = if gap {
                // p553: the gaps' blur fades out softly toward its edge (no hard square edge)
                let f = ((0.5 - d) / (32.0 / DOWN)).clamp(0.0, 1.0);
                f * f * (3.0 - 2.0 * f)
            } else if ball {
                // (all of the ball is this glass)
                (0.5 - d).clamp(0.0, 1.0)
            } else if orb {
                // p579: the Siri orb's glass bends only in its lower half (as Apple's listening orb: the top is its dark
                // glass), coming in softly just under its middle
                // p598: from a little higher, above anywhere the tilted streak reaches, so all of the clear glass under
                // it is bent and barely blurred (the change from the launcher's blur hides under the top's dark glass)
                let t = ((py / hy.max(1.0) + 0.34) / 0.14).clamp(0.0, 1.0);
                (0.5 - d).clamp(0.0, 1.0) * t * t * (3.0 - 2.0 * t)
            } else if cover {
                (0.5 - d).clamp(0.0, 1.0)
            } else {
                k * k * (3.0 - 2.0 * k) * (0.5 - d).clamp(0.0, 1.0)
            };
            // fading down: with Notch-Land's own blur the strong blur thins toward the bottom (over a light one); with
            // Windows' blur the light live picture shows more and more toward the bottom
            let (a, g8) = if fade > 0 {
                let t = ((py + hy) / h).clamp(0.0, 1.0);
                let s = ((t - 0.1) / 0.9).clamp(0.0, 1.0);
                let strong = 1.0 - (1.0 - f_end) * s * s * (3.0 - 2.0 * s);
                if cover {
                    (a, (strong * 255.0 + 0.5) as u8)
                } else {
                    // (with Windows' blur too: the strong blur fades out toward the bottom, so the light one shows)
                    (a.max((1.0 - strong) * (0.5 - d).clamp(0.0, 1.0)), (strong * 255.0 + 0.5) as u8)
                }
            } else {
                (a, 255)
            };
            let a8 = (a * 255.0 + 0.5) as u8;
            let (vx, vy) = if ball {
                let big_r = hx.min(hy).max(1.0);
                let (x, y) = ball_look(px / big_r, py / big_r);
                (x * big_r, y * big_r)
            } else if orb {
                // a glass ball turns what is behind it upside down: each point looks through the middle to the
                // other side, nearer the middle in the centre and farther out toward the rim
                let big_r = hx.min(hy).max(1.0);
                let u = ((px * px + py * py).sqrt() / big_r).min(1.0);
                let m = 0.55 + 0.30 * u * u;
                // (p579: as strong as the glass bend setting says, full at the usual setting)
                let s = (amt / 0.9).clamp(0.2, 1.0);
                (-px * (1.0 + m) * s, -py * (1.0 + m) * s)
            } else if twist {
                // straight in from past the edge all the way round, and hardest at the corners (where the normal points
                // out at 45 degrees), so what lies beyond a corner is drawn into it and stretched round the curve
                let corner = 2.0 * nx.abs() * ny.abs();
                // (the launcher's corners a little gentler than the Control Center's)
                let boost = 1.0 + (if bottom { 0.75 } else { 1.25 + extra }) * corner;
                (pull * nx * boost, pull * ny * boost)
            } else {
                {
                    // stronger, and turned as well: the picture behind the rim moves away from the middle of each
                    // edge (right on the right half of the top and the bottom, left on the left half, down on the lower
                    // half of each side, up on the upper half), the turn fading to nothing at the middle of the edge
                    // (so it joins smoothly)
                    let pull = pull * gain;
                    // (the clear look: no turn, only the fold)
                    let shear = if clear { 0.0 } else { pull * WARP_SHEAR };
                    let mid = {
                        // (the clear look: the full lean over the outer half of each edge)
                        let t = (py.abs() / (if clear { hy * 0.5 } else { hy }).max(1.0)).clamp(0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    };
                    {
                        // (across the top and the bottom: the right half turns right, the left half turns left)
                        let midx = {
                            let t = (px.abs() / (if clear { hx * 0.5 } else { hx }).max(1.0)).clamp(0.0, 1.0);
                            t * t * (3.0 - 2.0 * t)
                        };
                        let (bx, by) = (
                            way * nx * pull - shear * rny.abs() * px.signum() * midx,
                            way * ny * pull - shear * rnx.abs() * py.signum() * mid,
                        );
                        if clear {
                            // (the clear look: on the corner curves what is behind also spreads away from the middle of the
                            // corner, so a line running straight into a corner fans out along the rim instead of staying
                            // straight; nothing changes on the straight edges)
                            let cw = (2.0 * rnx.abs() * rny.abs() * 1.6).clamp(0.0, 1.0);
                            let arc = cw * cw * (3.0 - 2.0 * cw);
                            let (tx, ty) = (-rny, rnx);
                            let mt = (px.signum() * tx + py.signum() * ty) * std::f32::consts::FRAC_1_SQRT_2;
                            let s = CLEAR_SPREAD * pull * arc * mt * 2.0;
                            (bx + s * tx, by + s * ty)
                        } else {
                            (bx, by)
                        }
                    }
                }
            };
            // the bottom edge (0x40): what is inside stretches toward the edge as it leaves, so the words and their mirror
            // stretch and hang on before they part (the top and the sides keep Apple's way). The bottom left leans to the
            // left and the bottom right to the right, less and less toward the middle; how much a pixel belongs to the
            // bottom rather than a side is eased across the corner, so there is no seam
            let (vx, vy, a8) = if bottom && !orb && py > 0.0 {
                let side_t = (0.5 + (qy - qx) / (2.0 * sband.max(1.0))).clamp(0.0, 1.0);
                let wb = side_t * side_t * (3.0 - 2.0 * side_t) * sk.clamp(0.0, 1.0);
                if wb <= 0.0 {
                    (vx, vy, a8)
                } else {
                    let ks = 1.0 - (-d / sband).clamp(0.0, 1.0);
                    let u = 1.0 - ks;
                    let sp = sband * ((1.0 - 1.0 / q) + u.powf(q) / q - u);
                    let sa = if cover {
                        (0.5 - d).clamp(0.0, 1.0)
                    } else {
                        ks * ks * (3.0 - 2.0 * ks) * (0.5 - d).clamp(0.0, 1.0)
                    };
                    let fan = -(px / hx.max(1.0)).clamp(-1.0, 1.0) * 0.6;
                    let a2 = a8 as f32 / 255.0 * (1.0 - wb) + sa * wb;
                    (vx * (1.0 - wb) + sp * fan * wb, vy * (1.0 - wb) - sp * wb, (a2 * 255.0 + 0.5) as u8)
                }
            } else {
                (vx, vy, a8)
            };
            let o = ((j * cw + i) * 4) as usize;
            dispf[o..o + 4].copy_from_slice(&[enc(vx), enc(vy), 0.0, 1.0]);
            mask[o..o + 4].copy_from_slice(&[a8; 4]);
            grad[o..o + 4].copy_from_slice(&[g8; 4]);
        }
    }
    if quarter {
        let (w, half) = (cw as usize * 4, cw as usize / 2);
        for j in 0..rows as usize {
            let (line, cover) = (&mut dispf[j * w..(j + 1) * w], &mut mask[j * w..(j + 1) * w]);
            for i in 0..half {
                let (from, to) = (i * 4, w - 4 - i * 4);
                line.copy_within(from..from + 4, to);
                line[to] = 1.0 - line[to];
                cover.copy_within(from..from + 4, to);
            }
            let foot = (ch as usize - 1 - j) * w;
            if foot != j * w {
                dispf.copy_within(j * w..(j + 1) * w, foot);
                dispf[foot..foot + w].chunks_exact_mut(4).for_each(|p| p[1] = 1.0 - p[1]);
                mask.copy_within(j * w..(j + 1) * w, foot);
            }
        }
    }
    MapData {
        cw,
        ch,
        dispf,
        mask,
        grad,
        // (p633: the blur behind a panel is one blur, with its shade in it)
        fades: fade > 0 && back.is_none(),
        shade: back.is_some(),
        down: if ball { ball_down() } else { DOWN },
        blur: blur_small,
        // (the clear look: the rich colour of the recording)
        // (p633: behind a whole panel Apple's colours are as they come)
        sat: if back.is_some() {
            1.0
        } else if gap {
            GAP_SAT
        } else if ball {
            1.0
        } else if light || clear {
            1.8
        } else {
            1.3
        },
        scale: 2.0 * rng,
        rainbow: if ball {
            BALL_RAINBOW
        } else if clear {
            CLEAR_RAINBOW
        } else {
            1.0
        },
        band,
    }
}

/// p626: the blur behind a whole panel (see `back_fade`; `b`: how far in the panel begins): how much of it shows and how much of that is
/// the strong one, for each pixel of a picture this large. It is by far the largest piece of a panel, and it was worked out as the glass
/// of a button is, every pixel for itself: it took 45 to 100 thousandths of a second, nearly all of what a panel had to wait for before
/// it could open. It is soft all over and the same in all four quarters: how `far` it is to the edge is worked out for every fourth pixel
/// each way of one quarter, and what lies between is between.
fn back_look((cw, ch): (u32, u32), far: impl Fn(u32, u32) -> f32, b: f32, mask: &mut [u8], grad: &mut [u8]) {
    const G: u32 = 4;
    let (rows, cols) = (ch.div_ceil(2), cw.div_ceil(2));
    let across = (cols / G + 2) as usize;
    let grid: Vec<f32> = (0..rows / G + 2)
        .flat_map(|j| (0..across as u32).map(move |i| (i * G, j * G)))
        .map(|(i, j)| far(i, j))
        .collect();
    let part = |k: u32| (k % G) as f32 / G as f32;
    let (mut line, wide) = (vec![0f32; across], cw as usize * 4);
    let full = (back_fade(1.0).1 * 255.0 + 0.5) as u8;
    for j in 0..rows {
        let (at, fy) = ((j / G) as usize * across, part(j));
        for (i, l) in line.iter_mut().enumerate() {
            *l = grid[at + i] + (grid[at + across + i] - grid[at + i]) * fy;
        }
        let top = j as usize * wide;
        // p628: (most of a row is all blur, from the edge's fade on: filled at once)
        let depth = |i: u32| {
            let k = (i / G) as usize;
            (0.5 - line[k] - (line[k + 1] - line[k]) * part(i)) / b
        };
        let soft = (0..cols).step_by(G as usize).find(|i| depth(*i) >= 1.0).unwrap_or(cols);
        if soft < cols {
            mask[top + soft as usize * 4..top + (cw - soft) as usize * 4].fill(255);
            grad[top + soft as usize * 4..top + (cw - soft) as usize * 4].fill(full);
        }
        for i in 0..soft {
            let t = depth(i);
            let (a, g) = back_fade(t);
            for x in [i, cw - 1 - i] {
                let o = top + x as usize * 4;
                mask[o..o + 4].copy_from_slice(&[(a * 255.0 + 0.5) as u8; 4]);
                grad[o..o + 4].copy_from_slice(&[(g * 255.0 + 0.5) as u8; 4]);
            }
        }
        let foot = (ch - 1 - j) as usize * wide;
        if foot != top {
            mask.copy_within(top..top + wide, foot);
            grad.copy_within(top..top + wide, foot);
        }
    }
}

impl MapData {
    /// The part of the picture where any glass shows, with two empty pixels round it (left, top, right, bottom).
    fn inner(&self) -> [f32; 4] {
        let (w, h) = (self.cw as usize, self.ch as usize);
        let (mut l, mut t, mut r, mut b) = (w, h, 0, 0);
        for (y, row) in self.mask.chunks_exact(w * 4).enumerate() {
            let Some(first) = row.chunks_exact(4).position(|p| p[3] != 0) else { continue };
            let last = row.chunks_exact(4).rposition(|p| p[3] != 0).unwrap_or(first);
            (l, r) = (l.min(first), r.max(last + 1));
            (t, b) = (t.min(y), y + 1);
        }
        if r <= l {
            return [0.0, 0.0, 1.0, 1.0];
        }
        [l.saturating_sub(2) as f32, t.saturating_sub(2) as f32, (r + 2).min(w) as f32, (b + 2).min(h) as f32]
    }

    /// p628: where each pixel looks, written out.
    fn looks(&self) -> std::borrow::Cow<'_, [f32]> {
        if self.dispf.is_empty() {
            [0.5, 0.5, 0.0, 1.0].repeat((self.cw * self.ch) as usize).into()
        } else {
            (&self.dispf[..]).into()
        }
    }

    /// The one-pass shader's map: red and green where each pixel looks, blue how much of the glass shows.
    fn packed(&self) -> Vec<u16> {
        if self.dispf.is_empty() {
            const DOWN: u16 = 32768;
            // (p633: green: the light that is left, see `back_fade`)
            let of = |(m, g): (&[u8], &[u8])| [DOWN, u16::from(g[3]) * 257, u16::from(m[3]) * 257, u16::MAX];
            return self.mask.chunks_exact(4).zip(self.grad.chunks_exact(4)).flat_map(of).collect();
        }
        let mut v = vec![0u16; self.dispf.len()];
        for ((o, d), m) in v.chunks_exact_mut(4).zip(self.dispf.chunks_exact(4)).zip(self.mask.chunks_exact(4)) {
            let q = |x: f32| (x * 65535.0).round() as u16;
            o.copy_from_slice(&[q(d[0]), q(d[1]), u16::from(m[3]) * 257, u16::MAX]);
        }
        v
    }
}

/// p618: shapes worked out beforehand, off to the side (it takes up to a tenth of a second for a whole panel, and all the glass
/// waited for it): the newest last. The results' panel is ready before it opens, and so it is there at once.
static READY: Mutex<Vec<([i32; 6], std::sync::Arc<MapData>)>> = Mutex::new(Vec::new());
/// The one wanted now, and whether a thread is at it.
static READY_WANT: Mutex<(Option<[i32; 6]>, bool)> = Mutex::new((None, false));
/// Goes up each time everything is let go (what is still being worked out then is not kept either).
static READY_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// p618: whether the glass for this shape can be made at once. If not, it is worked out now, on a thread of its own.
pub fn make_ready(shape: [f32; 6], style: u8) -> bool {
    // (p627: nothing of the lens is made beforehand)
    if is_lens(style) {
        return true;
    }
    let key = map_key(&shape, style);
    if !running() || ready_data(&key).is_some() {
        return true;
    }
    let mut w = READY_WANT.lock().unwrap_or_else(|p| p.into_inner());
    w.0 = Some(key);
    if !w.1 {
        w.1 = std::thread::Builder::new().name("glass-ready".into()).spawn(ready_loop).is_ok();
    }
    // (no thread to be had: it is made when it is needed, as it was)
    !w.1
}

fn ready_loop() {
    loop {
        let key = {
            let mut w = READY_WANT.lock().unwrap_or_else(|p| p.into_inner());
            match w.0.take() {
                Some(k) if ready_data(&k).is_none() => k,
                _ => {
                    w.1 = false;
                    return;
                }
            }
        };
        let gen = READY_GEN.load(std::sync::atomic::Ordering::Relaxed);
        let d = std::sync::Arc::new(map_data(key));
        let mut r = READY.lock().unwrap_or_else(|p| p.into_inner());
        if gen != READY_GEN.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        r.push((key, d));
        if r.len() > 2 {
            r.remove(0);
        }
    }
}

fn ready_data(key: &[i32; 6]) -> Option<std::sync::Arc<MapData>> {
    READY.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|e| e.0 == *key).map(|e| e.1.clone())
}

/// p618: the launcher is closed: nothing is kept for it.
pub fn drop_ready() {
    READY_WANT.lock().unwrap_or_else(|p| p.into_inner()).0 = None;
    let mut r = READY.lock().unwrap_or_else(|p| p.into_inner());
    READY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    *r = Vec::new();
}

type Shape = ([i32; 6], std::sync::Arc<MapData>);

/// p624: these shapes, worked out at the same time on as many threads as this PC has to spare, each different one once (the Control
/// Center has six buttons exactly alike). A panel's shapes were made one after the other, all of them again each time it opened: 60 to
/// 80 thousandths of a second on a fast PC, more than its opening waits for on a slow one, and then its blur came in late, all at once.
/// Nothing of it is kept.
fn shapes_of(keys: impl Iterator<Item = [i32; 6]>) -> Vec<Shape> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let mut want: Vec<[i32; 6]> = Vec::new();
    for k in keys {
        if !want.contains(&k) && ready_data(&k).is_none() {
            want.push(k);
        }
    }
    // (one alone is made where it is needed)
    if want.len() < 2 {
        return Vec::new();
    }
    // (the largest first, so none is left waiting for it at the end)
    want.sort_by_key(|k| std::cmp::Reverse(i64::from(k[0]) * i64::from(k[1])));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut mine: Vec<Shape> = Vec::new();
        while let Some(k) = want.get(next.fetch_add(1, Relaxed)) {
            mine.push((*k, std::sync::Arc::new(map_data(*k))));
        }
        mine
    };
    let more = std::thread::available_parallelism().map_or(1, |n| n.get()).min(want.len()).min(6) - 1;
    std::thread::scope(|s| {
        let others: Vec<_> = (0..more).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
        let mut all = work();
        for t in others {
            all.extend(t.join().unwrap_or_default());
        }
        all
    })
}

/// A shape's maps as pictures on the graphics card; `one`: for the one-pass shader, else for Direct2D's own effects.
/// (`fresh`: worked out just now, see `shapes_of`.)
fn build_maps(dc: &ID2D1DeviceContext, key: [i32; 6], one: bool, fresh: &[Shape]) -> Result<Maps> {
    let made = fresh.iter().find(|f| f.0 == key).map(|f| f.1.clone());
    let d = made.or_else(|| ready_data(&key)).unwrap_or_else(|| std::sync::Arc::new(map_data(key)));
    let (cw, ch) = (d.cw, d.ch);
    unsafe {
        let size = D2D_SIZE_U { width: cw, height: ch };
        let plain = props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE);
        let of = |format| {
            let mut p = props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE);
            p.pixelFormat.format = format;
            p
        };
        let float = || of(DXGI_FORMAT_R32G32B32A32_FLOAT);
        let (mut map, mut apart) = (None, None);
        if one {
            let px = d.packed();
            let small = of(DXGI_FORMAT_R16G16B16A16_UNORM);
            let b = match dc.CreateBitmap(size, Some(px.as_ptr() as *const _), cw * 8, &small) {
                Ok(b) => b,
                // (this graphics card cannot take it: the same numbers in full precision)
                Err(_) => {
                    let f: Vec<f32> = px.iter().map(|v| f32::from(*v) / 65535.0).collect();
                    dc.CreateBitmap(size, Some(f.as_ptr() as *const _), cw * 16, &float())?
                }
            };
            map = Some(b.cast()?);
        } else {
            let looks = d.looks();
            let disp = match dc.CreateBitmap(size, Some(looks.as_ptr() as *const _), cw * 16, &float()) {
                Ok(b) => b,
                Err(_) => {
                    // this graphics card cannot take it: the same map in 8 bits (blue, green, red, alpha)
                    let mut d8 = vec![0u8; looks.len()];
                    for (px, f) in d8.chunks_exact_mut(4).zip(looks.chunks_exact(4)) {
                        px.copy_from_slice(&[0, (f[1] * 255.0).round() as u8, (f[0] * 255.0).round() as u8, 255]);
                    }
                    dc.CreateBitmap(size, Some(d8.as_ptr() as *const _), cw * 4, &plain)?
                }
            };
            let mask = dc.CreateBitmap(size, Some(d.mask.as_ptr() as *const _), cw * 4, &plain)?;
            apart = Some((disp.cast()?, mask.cast()?));
        }
        let grad = if d.fades {
            Some(dc.CreateBitmap(size, Some(d.grad.as_ptr() as *const _), cw * 4, &plain)?.cast()?)
        } else {
            None
        };
        let crop = dc.CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET))?;
        Ok(Maps {
            id: NEXT_MAP.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            key,
            made: Instant::now(),
            size: (cw as f32, ch as f32),
            crop_img: crop.cast()?,
            down: d.down,
            blur: d.blur,
            sat: d.sat,
            crop,
            map,
            apart,
            grad,
            shade: d.shade,
            mid: RefCell::new(None),
            veil: RefCell::new(None),
            lens: false,
            band: d.band,
            inner: d.inner(),
            scale: d.scale,
            rainbow: d.rainbow,
            wall_at: Cell::new([f32::NAN; 4]),
            zoom: Cell::new((1.0, 1.0)),
            seen: Cell::new((key, Instant::now())),
        })
    }
}

/// p627: the room for the picture under a piece of lens glass `w` x `h` large (small pixels, with what lies round it): a little more, in
/// steps, so that a piece that grows seldom needs another.
fn lens_room(dc: &ID2D1DeviceContext, w: f32, h: f32) -> Result<Maps> {
    let up = |v: f32| (v / LENS_STEP).ceil() * LENS_STEP;
    let (w, h) = (up(w), up(h));
    let size = D2D_SIZE_U { width: w as u32, height: h as u32 };
    let crop =
        unsafe { dc.CreateBitmap(size, None, 0, &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET))? };
    // (no shape has such a key)
    let key = [w as i32, h as i32, 0, -1, -1, -1];
    Ok(Maps {
        id: NEXT_MAP.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        key,
        made: Instant::now(),
        size: (w, h),
        crop_img: crop.cast()?,
        down: DOWN,
        blur: 0.0,
        sat: LENS_SAT,
        crop,
        map: None,
        apart: None,
        grad: None,
        shade: false,
        mid: RefCell::new(None),
        veil: RefCell::new(None),
        lens: true,
        band: 0.0,
        inner: [0.0, 0.0, w, h],
        scale: 0.0,
        rainbow: CLEAR_RAINBOW,
        wall_at: Cell::new([f32::NAN; 4]),
        zoom: Cell::new((1.0, 1.0)),
        seen: Cell::new((key, Instant::now())),
    })
}

/// The steps that room comes in, and how much too large it may be (small pixels).
const LENS_STEP: f32 = 32.0;
const LENS_SPARE: f32 = 160.0;

/// p627: the lens glass' effects: the heavy and the light blur of the picture under a piece, the shader, and the ruler it knows each pixel's
/// place by (as large as the largest piece so far; gone when no such glass shows).
struct LensFx {
    heavy: ID2D1Effect,
    light: ID2D1Effect,
    fx: ID2D1Effect,
    out: ID2D1Image,
    ruler: RefCell<Option<(f32, f32)>>,
}

impl LensFx {
    fn new(d2d: &ID2D1Factory1, dc: &ID2D1DeviceContext) -> Option<Self> {
        let fx = crate::glassfx::make_lens(d2d, dc)?;
        let blur = || unsafe { dc.CreateEffect(&CLSID_D2D1GaussianBlur) }.ok();
        let (heavy, light) = (blur()?, blur()?);
        unsafe {
            fx.SetInput(0, &output(&heavy).ok()?, true);
            fx.SetInput(1, &output(&light).ok()?, true);
        }
        let out = output(&fx).ok()?;
        Some(Self { heavy, light, fx, out, ruler: RefCell::new(None) })
    }

    /// The ruler for a picture this large.
    fn measure(&self, dc: &ID2D1DeviceContext, (w, h): (f32, f32)) -> Result<()> {
        let mut had = self.ruler.borrow_mut();
        let old = had.unwrap_or((0.0, 0.0));
        if old.0 >= w && old.1 >= h {
            return Ok(());
        }
        let (w, h) = (old.0.max(w).min(RULER), old.1.max(h).min(RULER));
        let (cw, ch) = (w as usize, h as usize);
        let at = |i: usize| ((i as f32 + 0.5) / RULER * 65535.0).round() as u16;
        let row: Vec<[u16; 4]> = (0..cw).map(|x| [at(x), 0, 0, 65535]).collect();
        let px: Vec<[u16; 4]> = (0..ch).flat_map(|y| row.iter().map(move |p| [p[0], at(y), 0, 65535])).collect();
        let mut p = props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE);
        p.pixelFormat.format = DXGI_FORMAT_R16G16B16A16_UNORM;
        unsafe {
            let size = D2D_SIZE_U { width: cw as u32, height: ch as u32 };
            let b = dc.CreateBitmap(size, Some(px.as_ptr() as *const _), cw as u32 * 8, &p)?;
            self.fx.SetInput(2, &b, true);
        }
        *had = Some((w, h));
        Ok(())
    }

    /// No such glass shows: the ruler is let go.
    fn rest(&self) {
        if self.ruler.borrow_mut().take().is_some() {
            unsafe {
                self.fx.SetInput(2, None, true);
                self.fx.SetInput(3, None, true);
                self.heavy.SetInput(0, None, true);
                self.light.SetInput(0, None, true);
            }
        }
    }
}

/// How many pixels the ruler can tell apart (the shader has the same number).
const RULER: f32 = 2048.0;

/// p604: the glass wave orb's ball: how far it looks at most (in its radius), its blur (in screen pixels, less
/// than one) and how much its colours part at the edge.
const BALL_REACH: f32 = 0.45;
const BALL_BLUR: f32 = 0.35;
const BALL_RAINBOW: f32 = 0.0;

/// p604: words are to be read through the glass wave orb's ball, and at half size they cannot be. So the ball is drawn at
/// full size, in a small patch of its own at the end of the live picture (below what the screen needs). Only made while that
/// orb is the chosen one: how wide and tall the patch is (0: none), and where it starts.
static BALL_WANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BALL_PATCH: [std::sync::atomic::AtomicU32; 2] =
    [std::sync::atomic::AtomicU32::new(0), std::sync::atomic::AtomicU32::new(0)];

/// p604: whether the glass wave orb is the chosen one (from the settings).
pub fn want_ball(on: bool) {
    if BALL_WANT.swap(on, std::sync::atomic::Ordering::Relaxed) != on && running() {
        // (the live picture is made again, with the patch or without it)
        display_changed();
    }
}

/// The patch for a live picture `h` tall: how tall the picture is with it.
fn ball_patch(h: f32) -> f32 {
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96) as f32 / 96.0;
    let side = if BALL_WANT.load(std::sync::atomic::Ordering::Relaxed) { (52.0 * dpi).ceil() * 2.0 } else { 0.0 };
    BALL_PATCH[0].store(side as u32, std::sync::atomic::Ordering::Relaxed);
    BALL_PATCH[1].store(h as u32, std::sync::atomic::Ordering::Relaxed);
    h + side
}

/// The middle of the patch in the live picture, when there is one.
pub fn ball_mid() -> Option<(f32, f32)> {
    let [side, top] = [&BALL_PATCH[0], &BALL_PATCH[1]].map(|v| v.load(std::sync::atomic::Ordering::Relaxed) as f32);
    (side > 0.0).then_some((side * 0.5, top + side * 0.5))
}

fn ball_down() -> f32 {
    if ball_mid().is_some() {
        1.0
    } else {
        DOWN
    }
}

/// p604: where the glass wave orb's ball looks, as a step from the place itself (both in the ball's radius, down is more).
/// What is behind stays upright: large and nearly flat in the middle, stretched outward into a fan from half way out, and
/// folded over once more in the last fifth.
fn ball_look(u: f32, v: f32) -> (f32, f32) {
    // how far out it looks, at these places from the middle out
    const AT: [(f32, f32); 6] = [(0.0, 0.0), (0.40, 0.38), (0.54, 0.54), (0.75, 0.65), (0.88, 0.70), (0.98, 0.60)];
    // (beside the light, in the middle's height, it bends less from side to side)
    let t = ((v - 0.10) / 0.35).clamp(0.0, 1.0);
    let flat = 0.30 + 0.70 * t * t * (3.0 - 2.0 * t);
    let e = (u * u * flat + v * v).sqrt();
    let i = AT.iter().rposition(|p| p.0 <= e).unwrap_or(0).min(AT.len() - 2);
    let (a, b) = (AT[i], AT[i + 1]);
    let to = a.1 + (b.1 - a.1) * ((e - a.0) / (b.0 - a.0)).min(1.0);
    let k = to / e.max(0.001) - 1.0;
    (u * k, v * k)
}

/// The rim's curve, 0 where the band starts to 1 at the edge: the drop of a quarter circle, eased just short of the
/// vertical at the very edge so the last pixel does not shimmer.
fn rim(k: f32) -> f32 {
    const EDGE: f32 = 0.97;
    let top = 1.0 - (1.0 - EDGE * EDGE).sqrt();
    let x = (k * EDGE).min(EDGE);
    (1.0 - (1.0 - x * x).max(0.0).sqrt()) / top
}

/// A screen was plugged in or out, or the main screen's resolution or scale changed, or the PC woke up: the live picture is
/// made again for the main screen as it is now, a moment later (Windows sends several of these in a row). The glass windows
/// keep showing it: the same live picture, only its capture and its size are new. Before, the glass stayed broken until the
/// app was restarted.
pub fn display_changed() {
    diag(format_args!("Windows said the screens changed (or the PC woke up)"));
    FAILED.with(|f| f.set(false));
    let t = DISPLAY_TIMER.with(|t| t.get());
    unsafe {
        if t != 0 {
            let _ = KillTimer(None, t);
        }
        let id = SetTimer(None, 0, 800, Some(display_settled));
        DISPLAY_TIMER.with(|c| c.set(id));
    }
}

unsafe extern "system" fn display_settled(_h: HWND, _m: u32, _id: usize, _t: u32) {
    let t = DISPLAY_TIMER.with(|t| t.replace(0));
    if t != 0 {
        let _ = KillTimer(None, t);
    }
    if !running() {
        return;
    }
    // p556: the window by window way starts again for the screens as they are now
    if see_through_on() {
        stop_capture();
        FAILED.with(|f| f.set(false));
        return;
    }
    match rebuild_capture() {
        Ok(()) => crate::log!("glass bend: the screens changed; the live picture follows them"),
        Err(e) => {
            crate::log!("glass bend: the screens changed and the live picture could not follow ({e}); it starts again");
            stop_capture();
        }
    }
    redo();
    DIRTY.store(true, std::sync::atomic::Ordering::Relaxed);
    flush();
}

/// The capture made again for the main screen as it is now, on the same graphics card, into the same live picture (made the
/// new screen's size).
fn rebuild_capture() -> Result<()> {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let m = mi.rcMonitor;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = interop.CreateForMonitor(mon)?;
        let small =
            (((m.right - m.left) as f32 / DOWN).ceil().max(1.0), ((m.bottom - m.top) as f32 / DOWN).ceil().max(1.0));
        let (pool, session) = {
            let mut g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
            let Some(s) = g.as_mut() else { return Err(fail()) };
            for p in s.pieces.values_mut() {
                p.maps = None;
            }
            let Some(gpu) = s.gpu.as_mut() else { return Err(fail()) };
            let _ = gpu.session.Close();
            let _ = gpu.pool.Close();
            let dxgi: IDXGIDevice = gpu.swapchain.GetDevice()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                1,
                item.Size()?,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            pace_reset();
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            DIRTY_OK.store(
                session
                    .SetDirtyRegionMode(windows::Graphics::Capture::GraphicsCaptureDirtyRegionMode::ReportOnly)
                    .is_ok(),
                std::sync::atomic::Ordering::Relaxed,
            );
            // the live picture at the new size (its buffer is let go first, then taken again)
            gpu.dc.SetTarget(None);
            *gpu.shot.borrow_mut() = None;
            *gpu.spare.borrow_mut() = None;
            if let Some(f) = gpu.held.take() {
                let _ = f.Close();
            }
            gpu.two.set(false);
            gpu.last.set(0);
            let spare = gpu.dc.CreateBitmap(
                D2D_SIZE_U { width: 1, height: 1 },
                None,
                0,
                &props(D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET),
            )?;
            drop(std::mem::replace(&mut gpu.target, spare));
            gpu.swapchain.ResizeBuffers(
                0,
                small.0 as u32,
                ball_patch(small.1) as u32,
                DXGI_FORMAT_UNKNOWN,
                windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            let buf: IDXGISurface = gpu.swapchain.GetBuffer(0)?;
            gpu.target = gpu.dc.CreateBitmapFromDxgiSurface(
                &buf,
                Some(&props(
                    D2D1_ALPHA_MODE_PREMULTIPLIED,
                    D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                )),
            )?;
            gpu.dc.SetTarget(&gpu.target);
            gpu.dc.BeginDraw();
            gpu.dc.Clear(Some(&CLEAR));
            let drawn = gpu.dc.EndDraw(None, None);
            gpu.dc.SetTarget(None);
            drawn?;
            let _ = gpu.swapchain.Present(0, DXGI_PRESENT_DO_NOT_WAIT);
            redraw_all();
            gpu._item = item;
            gpu.pool = pool.clone();
            gpu.session = session.clone();
            gpu.origin = (m.left, m.top);
            (pool, session)
        };
        ORIGIN.with(|o| o.set((m.left, m.top)));
        pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(|_, _| {
            on_frame();
            Ok(())
        }))?;
        session.StartCapture()?;
        Ok(())
    }
}

/// The graphics card was reset or went away (it happens when a screen is plugged in, or the driver updates): the capture is
/// started again on the main thread's next check.
static LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn note_lost(e: &windows::core::Error) {
    // (D2DERR_RECREATE_TARGET, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG)
    let c = e.code().0 as u32;
    if matches!(c, 0x8899_000C | 0x887A_0005 | 0x887A_0007 | 0x887A_0006) {
        LOST.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Still wanted? (a window that shows has bent glass) It stops a second after it is not.
unsafe extern "system" fn check(_h: HWND, _m: u32, _id: usize, _t: u32) {
    // (the graphics card was reset: everything is made again on it, the glass windows pick the new picture up)
    if LOST.swap(false, std::sync::atomic::Ordering::Relaxed) {
        crate::log!("glass bend: the graphics card was reset; the live picture starts again");
        stop_capture();
        FAILED.with(|f| f.set(false));
        return;
    }
    // p556: the setting changed: the glass starts again the other way (the glass windows ask for it again)
    if ST_RESTART.swap(false, std::sync::atomic::Ordering::Relaxed) {
        stop_capture();
        FAILED.with(|f| f.set(false));
        return;
    }
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        // (busy drawing: the glass is in use; look again next time)
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    let s = g.get_or_insert_with(Shared::default);
    apply_pending(s);
    let wanted = s.pieces.values().any(|p| IsWindowVisible(HWND(p.hwnd as *mut _)).as_bool());
    drop(g);
    if wanted {
        UNUSED.with(|u| u.set(None));
        // p613: what moved elsewhere on the screen stopped: the usual rate again, and all the glass drawn once more
        if quiet() && clock_ms().saturating_sub(LAST_PIC.load(std::sync::atomic::Ordering::Relaxed)) > 300 {
            pace_usual();
            redraw_all();
            redo();
        }
        // a window made since the start is left out of the picture too (p556: not the window by window way)
        if !see_through_on() {
            exclude_own(true);
        }
        return;
    }
    // p552: kept warm a moment (the pointer is on the menu bar's icons)
    if clock_ms() < WARM_UNTIL.load(std::sync::atomic::Ordering::Relaxed) {
        UNUSED.with(|u| u.set(None));
        return;
    }
    let since = UNUSED.with(|u| u.get()).unwrap_or_else(Instant::now);
    UNUSED.with(|u| u.set(Some(since)));
    if since.elapsed().as_secs_f32() > IDLE_S {
        stop_capture();
    }
}

/// Stops the capture and gives its memory back (Notch-Land's windows show in screen captures again).
fn stop_capture() {
    // p556: the windows filmed one by one are let go first
    st_stop();
    SHOWN.lock().unwrap_or_else(|p| p.into_inner()).clear();
    // p558: nothing is drawn any more (a piece is shown again only once the new live picture has drawn it)
    *DRAWN.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let t = TIMER.with(|t| t.replace(0));
    if t != 0 {
        unsafe {
            let _ = KillTimer(None, t);
        }
    }
    SURFACE.with(|s| *s.borrow_mut() = None);
    UNUSED.with(|u| u.set(None));
    // (p613: the next capture starts at Windows' own rate)
    pace_reset();
    let gpu = with(|s| {
        // the maps belong to the device that goes away
        for p in s.pieces.values_mut() {
            p.maps = None;
        }
        s.gpu.take()
    });
    if let Some(g) = gpu {
        if let Some(f) = g.held.take() {
            let _ = f.Close();
        }
        let _ = g.session.Close();
        let _ = g.pool.Close();
        drop(g);
        exclude_own(false);
        crate::log!("glass bend: live picture stopped");
        diag(format_args!("the live picture stopped"));
    }
}

/// Notch-Land's windows left out of screen captures (`true`) or back in them (`false`). Only the windows this
/// left out are let back in: a window that was already out (the desktop widgets keep themselves out so their glass
/// sees only the wallpaper; "hide from screen capture" in the settings) is never touched.
fn exclude_own(on: bool) {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let on = lp.0 != 0;
        if on && !HIDDEN.with(|s| s.borrow().contains(&(h.0 as isize))) {
            let mut aff = 0u32;
            if GetWindowDisplayAffinity(h, &mut aff).is_ok() && aff != WDA_NONE.0 {
                return BOOL(1);
            }
        }
        let changed = HIDDEN.with(|s| {
            let mut s = s.borrow_mut();
            if on {
                s.insert(h.0 as isize)
            } else {
                s.remove(&(h.0 as isize))
            }
        });
        if changed {
            diag(format_args!(
                "{} put {} screen copies",
                win_kind(h.0 as isize),
                if on { "out of" } else { "back into" }
            ));
            let _ = SetWindowDisplayAffinity(h, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
        } else if on {
            // already on the list, but if something put it back into captures (the launcher did, closing), it is
            // left out again
            let mut aff = 0u32;
            if GetWindowDisplayAffinity(h, &mut aff).is_ok() && aff == WDA_NONE.0 {
                diag(format_args!("{} was back in screen copies: put out again", win_kind(h.0 as isize)));
                let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(on as isize));
    }
    if !on {
        HIDDEN.with(|s| s.borrow_mut().clear());
    }
}

// =================================================================================================================
// p556: glass that screenshots, recordings and screen sharing can see (Settings -> Glass, experimental).
//
// The usual way films the whole screen, so Notch-Land's windows have to stay out of every screen picture (else the
// glass would film itself and smear). This way films each window that lies behind the glass on its own (Windows'
// window capture, the one recorders use for one window), and the desktop (wallpaper and icons), and lays them together
// in their order into one picture of the screen. Notch-Land's windows are in none of those pictures, so they can stay
// in screen pictures: Snipping Tool, PrtScn, recorders and screen sharing see the glass as it is, live.
//
// It costs about the same as the usual way with a few windows behind the glass: only windows that lie behind a piece of
// glass are filmed (at most six; one that covers a piece all over hides the ones under it there), the desktop only when
// some glass shows it, and the picture is laid together only where the glass is.

/// The setting is on.
static SEE_THROUGH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The setting changed while the glass ran: it starts again the other way.
static ST_RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// At most this many windows are filmed at once.
const ST_MAX: usize = 6;
/// How often the windows behind the glass are looked up (ms).
const ST_SCAN_MS: u32 = 100;
/// p612: with nobody at the PC (no key, no pointer for CALM_MS) nothing moves a window: the checks come less often (this,
/// and `check` every CHECK_CALM_MS), and only every second one looks through the windows. The first touch has them back.
const ST_CALM_MS: u32 = 250;
const CHECK_CALM_MS: u32 = 750;
const CALM_MS: u32 = 1500;

thread_local! {
    /// The checks come less often now; which one this is.
    static CALM: Cell<(bool, u32)> = const { Cell::new((false, 0)) };
}

/// Nobody is at the PC. `CALM` follows, and both timers with it.
fn calm() -> bool {
    let now = crate::util::quiet_ms() > CALM_MS;
    let (was, n) = CALM.with(|c| c.get());
    CALM.with(|c| c.set((now, n.wrapping_add(1))));
    if now != was {
        // (a timer without a window is replaced under its own number)
        let pace = |id: usize, ms: u32, f: windows::Win32::UI::WindowsAndMessaging::TIMERPROC| match id {
            0 => 0,
            id => match unsafe { SetTimer(None, id, ms, f) } {
                0 => id,
                new => new,
            },
        };
        ST_TIMER.with(|t| t.set(pace(t.get(), if now { ST_CALM_MS } else { ST_SCAN_MS }, Some(st_scan))));
        TIMER.with(|t| t.set(pace(t.get(), if now { CHECK_CALM_MS } else { CHECK_MS }, Some(check))));
    }
    now
}

thread_local! {
    static ST_TIMER: Cell<usize> = const { Cell::new(0) };
}

/// Settings -> "Glass that screenshots and recordings can see".
pub fn set_see_through(on: bool) {
    if SEE_THROUGH.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        crate::log!("glass bend: glass seen by screenshots and recordings {}", if on { "on" } else { "off" });
        if running() {
            ST_RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// The glass is made from the windows behind it, one by one (and stays in screen pictures).
pub fn see_through_on() -> bool {
    SEE_THROUGH.load(std::sync::atomic::Ordering::Relaxed)
}

/// One window, filmed on its own.
struct WinCap {
    hwnd: isize,
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The size of its newest picture (pixels).
    size: (i32, i32),
    /// Its newest picture as Direct2D reads it (with the buffer it wraps).
    pic: Option<(usize, ID2D1Bitmap1)>,
    /// It may be see-through in places (a layered window): what lies under it shows there.
    clear: bool,
    /// When it was last behind the glass (it is let go a moment after it no longer is).
    wanted: Instant,
    /// When its filming started (the glass waits a moment for its first picture, so it never shows a hole).
    born: Instant,
}

struct Behind {
    device: IDirect3DDevice,
    /// The screen's size (pixels).
    size: (u32, u32),
    caps: Vec<WinCap>,
    /// The windows behind the glass, bottom first (the desktop's own first), with where each was (screen pixels: left,
    /// top, right, bottom).
    order: Vec<(isize, [i32; 4])>,
    /// Windows that cannot be filmed (tried again after five seconds).
    bad: Vec<(isize, Instant)>,
    /// The picture of the screen laid together from them.
    pic: Option<ID2D1Bitmap1>,
}

// (used only while the lock is held, on the glass's own device, made for use from more than one thread)
unsafe impl Send for Behind {}

static BEHIND: Mutex<Option<Behind>> = Mutex::new(None);

/// Where a window is on the screen as it is seen (without its invisible resize border; screen pixels).
fn st_rect(h: isize) -> Option<[i32; 4]> {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let mut rc = RECT::default();
    let hw = HWND(h as *mut _);
    unsafe {
        if DwmGetWindowAttribute(
            hw,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            GetWindowRect(hw, &mut rc).ok()?;
        }
    }
    (rc.right > rc.left && rc.bottom > rc.top).then_some([rc.left, rc.top, rc.right, rc.bottom])
}

/// p569: where the windows of other apps are (screen pixels): shown, not minimised, not hidden away on another
/// desktop, not click-through, and not the desktop's own or the taskbar (which never move). A widget's glass takes its
/// picture only where none of them lies, so it shows only the desktop.
fn foreign_screen() -> Vec<[i32; 4]> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, GetWindowThreadProcessId, IsIconic, GWL_EXSTYLE, WS_EX_TRANSPARENT,
        };
        let v = &mut *(lp.0 as *mut Vec<[i32; 4]>);
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return BOOL(1);
        }
        if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == windows::Win32::System::Threading::GetCurrentProcessId() {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0 {
            return BOOL(1);
        }
        let kind = win_kind(h.0 as isize);
        if matches!(kind.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return BOOL(1);
        }
        if let Some(r) = st_rect(h.0 as isize) {
            v.push(r);
        }
        BOOL(1)
    }
    let mut v: Vec<[i32; 4]> = Vec::with_capacity(32);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// The same in the live picture's pixels (its corner at `origin` on the screen).
fn foreign_rects(origin: (i32, i32)) -> Vec<[f32; 4]> {
    foreign_screen()
        .iter()
        .map(|r| {
            [(r[0] - origin.0) as f32, (r[1] - origin.1) as f32, (r[2] - origin.0) as f32, (r[3] - origin.1) as f32]
        })
        .collect()
}

/// p569: a window of another app lies over this part of the screen (screen pixels: left, top, right, bottom).
pub fn foreign_over(r: [i32; 4]) -> bool {
    foreign_screen().iter().any(|w| w[0] < r[2] && r[0] < w[2] && w[1] < r[3] && r[1] < w[3])
}

/// Where the glass is (screen pixels), with the margin each piece takes its picture from.
fn st_areas(pieces: &HashMap<(usize, usize), Piece>) -> Vec<[i32; 4]> {
    let mut v = Vec::with_capacity(pieces.len());
    for p in pieces.values() {
        let Some((wl, wt)) = win_pos(p.hwnd) else { continue };
        let (cx, cy) = (wl as f32 + p.shape[0] + p.shape[2] * 0.5, wt as f32 + p.shape[1] + p.shape[3] * 0.5);
        let (w, h) = match p.maps.as_ref() {
            Some(m) => (m.size.0 * DOWN * m.zoom.get().0, m.size.1 * DOWN * m.zoom.get().1),
            None => (p.shape[2] + 128.0, p.shape[3] + 128.0),
        };
        if w < 1.0 || h < 1.0 {
            continue;
        }
        v.push([
            (cx - w * 0.5).floor() as i32 - 2,
            (cy - h * 0.5).floor() as i32 - 2,
            (cx + w * 0.5).ceil() as i32 + 2,
            (cy + h * 0.5).ceil() as i32 + 2,
        ]);
    }
    v
}

fn st_meets(a: &[i32; 4], b: &[i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Films one window on its own; each new picture of it redraws the glass.
fn st_film(device: &IDirect3DDevice, h: isize) -> Result<WinCap> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(h as *mut _))? };
    let size = item.Size()?;
    let pool =
        Direct3D11CaptureFramePool::CreateFreeThreaded(device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size)?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    // (its menus and pop-ups with it, where Windows can: Windows 11 24H2)
    let _ = session.SetIncludeSecondaryWindows(true);
    let clear = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED};
        GetWindowLongW(HWND(h as *mut _), GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0
    };
    pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
        st_frame(h);
        Ok(())
    }))?;
    session.StartCapture()?;
    Ok(WinCap {
        hwnd: h,
        _item: item,
        pool,
        session,
        size: (size.Width, size.Height),
        pic: None,
        clear,
        wanted: Instant::now(),
        born: Instant::now(),
    })
}

/// Starts the window by window way (the glass has just started).
fn st_start(device: &IDirect3DDevice, size: (u32, u32)) {
    *BEHIND.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(Behind { device: device.clone(), size, caps: Vec::new(), order: Vec::new(), bad: Vec::new(), pic: None });
    CALM.with(|c| c.set((false, 0)));
    let t = unsafe { SetTimer(None, 0, ST_SCAN_MS, Some(st_scan)) };
    ST_TIMER.with(|c| c.set(t));
    crate::log!("glass bend: the glass is made from the windows behind it (screenshots and recordings see it)");
    diag(format_args!("window by window started"));
}

/// Stops it and lets go of every window it films (the glass stops, or starts again the other way).
fn st_stop() {
    let t = ST_TIMER.with(|c| c.replace(0));
    if t != 0 {
        unsafe {
            let _ = KillTimer(None, t);
        }
    }
    let b = BEHIND.lock().unwrap_or_else(|p| p.into_inner()).take();
    // (closed outside the lock: a picture on its way may be waiting for it)
    if let Some(b) = b {
        for c in b.caps {
            let _ = c.session.Close();
            let _ = c.pool.Close();
        }
    }
}

/// The windows on the screen that can be behind the glass, top first: shown, not minimised, not hidden away on another
/// desktop, and not Notch-Land's own.
unsafe extern "system" fn st_each(h: HWND, lp: LPARAM) -> BOOL {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsIconic};
    let v = &mut *(lp.0 as *mut Vec<(isize, [i32; 4])>);
    if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    if pid == windows::Win32::System::Threading::GetCurrentProcessId() {
        return BOOL(1);
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0 {
        return BOOL(1);
    }
    if let Some(r) = st_rect(h.0 as isize) {
        v.push((h.0 as isize, r));
    }
    BOOL(1)
}

/// Every tenth of a second: which windows lie behind the glass now. New ones are filmed, ones no longer behind it
/// are let go a moment later, and the glass is drawn again when one moved or the order changed.
unsafe extern "system" fn st_scan(_h: HWND, _m: u32, _id: usize, _t: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowLongW, IsWindow, GWL_EXSTYLE, WS_EX_LAYERED};
    let mut gone: Vec<WinCap> = Vec::new();
    if calm()
        && CALM.with(|c| c.get().1) % 2 == 1
        && PENDING.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
        && !DIRTY.load(std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    {
        let mut g = match SHARED.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            // (busy drawing: next time)
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let Some(s) = g.as_mut() else { return };
        apply_pending(s);
        let areas = st_areas(&s.pieces);
        let mut bg = BEHIND.lock().unwrap_or_else(|p| p.into_inner());
        let Some(b) = bg.as_mut() else { return };
        let mut wins: Vec<(isize, [i32; 4])> = Vec::with_capacity(64);
        let _ = EnumWindows(Some(st_each), LPARAM(&mut wins as *mut _ as isize));
        // top first: a window that covers a piece all over hides what lies under it there (a see-through one does not)
        let mut covered = vec![false; areas.len()];
        let mut want: Vec<(isize, [i32; 4])> = Vec::new();
        // the desktop's own windows (the wallpaper and the icons; on older Windows two or three of them), bottom first
        let mut desk: Vec<(isize, [i32; 4])> = Vec::new();
        for (h, r) in wins {
            if covered.iter().all(|c| *c) {
                break;
            }
            // (a window that cannot be filmed hides nothing: what is under it is shown instead of a hole)
            if b.bad.iter().any(|x| x.0 == h) {
                continue;
            }
            let kind = win_kind(h);
            if kind == "Progman" || kind == "WorkerW" {
                if desk.len() < 3 && areas.iter().any(|a| st_meets(a, &r)) {
                    desk.insert(0, (h, r));
                }
                continue;
            }
            if want.len() >= ST_MAX {
                continue;
            }
            let clear = GetWindowLongW(HWND(h as *mut _), GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0;
            let mut hit = false;
            for (i, a) in areas.iter().enumerate() {
                if covered[i] || !st_meets(a, &r) {
                    continue;
                }
                hit = true;
                if !clear && r[0] <= a[0] && r[1] <= a[1] && r[2] >= a[2] && r[3] >= a[3] {
                    covered[i] = true;
                }
            }
            if hit {
                want.push((h, r));
            }
        }
        want.reverse();
        // (the desktop only where some glass still shows it)
        if !covered.iter().all(|c| *c) {
            desk.extend(want);
            want = desk;
        }
        let now = Instant::now();
        for h in want.iter().map(|w| w.0) {
            if let Some(c) = b.caps.iter_mut().find(|c| c.hwnd == h) {
                c.wanted = now;
                continue;
            }
            if b.bad.iter().any(|x| x.0 == h) {
                continue;
            }
            match st_film(&b.device, h) {
                Ok(c) => {
                    diag(format_args!("{} is filmed for the glass", win_kind(h)));
                    b.caps.push(c);
                }
                Err(e) => {
                    diag(format_args!("{} cannot be filmed ({e})", win_kind(h)));
                    b.bad.push((h, now));
                }
            }
        }
        b.bad.retain(|x| x.1.elapsed().as_secs() < 5);
        let mut i = 0;
        while i < b.caps.len() {
            let c = &b.caps[i];
            if c.wanted.elapsed().as_millis() > 1500 || !IsWindow(Some(HWND(c.hwnd as *mut _))).as_bool() {
                gone.push(b.caps.swap_remove(i));
            } else {
                i += 1;
            }
        }
        // (a window moved, came or went: the glass over where it was and where it is is drawn again; windows that only
        // changed places: all of it)
        if b.order != want {
            let same = b.order.len() == want.len() && b.order.iter().all(|x| want.contains(x));
            if same {
                redraw_all();
            } else if let Some(gpu) = s.gpu.as_ref() {
                let (ox, oy) = (gpu.origin.0 as f32, gpu.origin.1 as f32);
                let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(v) = seen.as_mut() {
                    for x in
                        b.order.iter().filter(|x| !want.contains(x)).chain(want.iter().filter(|x| !b.order.contains(x)))
                    {
                        v.push([x.1[0] as f32 - ox, x.1[1] as f32 - oy, x.1[2] as f32 - ox, x.1[3] as f32 - oy]);
                    }
                }
            }
            b.order = want;
            redo();
        }
    }
    // (closed outside the locks)
    for c in gone {
        diag(format_args!("{} is no longer filmed", win_kind(c.hwnd)));
        let _ = c.session.Close();
        let _ = c.pool.Close();
    }
}

/// A new picture of one of the windows behind the glass (on Windows' capture thread): kept, and the glass drawn again.
fn st_frame(hwnd: isize) {
    let mut g = SHARED.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = g.as_mut() else { return };
    apply_pending(s);
    let Shared { gpu, pieces } = s;
    let Some(gpu) = gpu.as_ref() else { return };
    let mut bg = BEHIND.lock().unwrap_or_else(|p| p.into_inner());
    let Some(b) = bg.as_mut() else { return };
    let device = b.device.clone();
    let Some(c) = b.caps.iter_mut().find(|c| c.hwnd == hwnd) else { return };
    let Ok(frame) = c.pool.TryGetNextFrame() else { return };
    let got = (|| -> Result<()> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let shot: IDXGISurface = unsafe { access.GetInterface()? };
        let id = shot.as_raw() as usize;
        if c.pic.as_ref().map_or(true, |k| k.0 != id) {
            // (an ordinary window is solid all over: what Windows leaves in its corners is not used as see-through)
            let alpha = if c.clear { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE };
            let bm =
                unsafe { gpu.dc.CreateBitmapFromDxgiSurface(&shot, Some(&props(alpha, D2D1_BITMAP_OPTIONS_NONE)))? };
            c.pic = Some((id, bm));
        }
        Ok(())
    })();
    // the window changed size: its pictures follow (the next one comes at the new size)
    let content = frame.ContentSize().ok();
    let _ = frame.Close();
    if let Some(cs) = content {
        if cs.Width > 0 && cs.Height > 0 && (cs.Width, cs.Height) != c.size {
            c.size = (cs.Width, cs.Height);
            let _ = c.pool.Recreate(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, cs);
        }
    }
    if got.is_err() {
        return;
    }
    // (what changed: where this window is)
    if let Some(r) = st_rect(hwnd) {
        let (ox, oy) = (gpu.origin.0 as f32, gpu.origin.1 as f32);
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(v) = seen.as_mut() {
            v.push([r[0] as f32 - ox, r[1] as f32 - oy, r[2] as f32 - ox, r[3] as f32 - oy]);
        }
    }
    // (at most about 60 times a second; a picture left undrawn is drawn a moment later if no newer one comes)
    let since = clock_ms().saturating_sub(LAST_FRAME.load(std::sync::atomic::Ordering::Relaxed));
    if since < 15 {
        TAIL.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut w = WAKE.lock().unwrap_or_else(|p| p.into_inner());
        *w = true;
        WAKE_CV.notify_one();
        return;
    }
    let begun = clock_ms();
    if st_compose(gpu, pieces, b) {
        LAST_BEGUN.store(begun, std::sync::atomic::Ordering::Relaxed);
        if let Err(e) = draw(gpu, pieces, None) {
            diag(format_args!("drawing the glass failed: {e}"));
            note_lost(&e);
        }
        LAST_FRAME.store(clock_ms(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Lays the pictures of the desktop and the windows behind the glass together, bottom first, where the glass is, into one
/// picture of the screen, and hands it to the glass. False when there is nothing to show yet.
fn st_compose(gpu: &Gpu, pieces: &HashMap<(usize, usize), Piece>, b: &mut Behind) -> bool {
    let dc = &gpu.dc;
    let (ox, oy) = gpu.origin;
    let (sw, sh) = (b.size.0 as f32, b.size.1 as f32);
    // where the glass is, kept inside the screen
    let mut reg = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for a in st_areas(pieces) {
        reg = [
            reg[0].min((a[0] - ox) as f32),
            reg[1].min((a[1] - oy) as f32),
            reg[2].max((a[2] - ox) as f32),
            reg[3].max((a[3] - oy) as f32),
        ];
    }
    let reg = [reg[0].max(0.0), reg[1].max(0.0), reg[2].min(sw), reg[3].min(sh)];
    if reg[2] <= reg[0] || reg[3] <= reg[1] {
        return false;
    }
    unsafe {
        if b.pic.is_none() {
            b.pic = dc
                .CreateBitmap(
                    D2D_SIZE_U { width: b.size.0, height: b.size.1 },
                    None,
                    0,
                    &props(D2D1_ALPHA_MODE_IGNORE, D2D1_BITMAP_OPTIONS_TARGET),
                )
                .ok();
        }
        let Some(pic) = b.pic.clone() else { return false };
        // (a window just filmed: the glass keeps what it showed until its first picture comes, at most half a second)
        if b.order
            .iter()
            .any(|(h, _)| b.caps.iter().any(|c| c.hwnd == *h && c.pic.is_none() && c.born.elapsed().as_millis() < 500))
        {
            return false;
        }
        // (where each window is now: one being dragged is drawn where it is, not where it was at the last look)
        let list: Vec<(isize, [i32; 4])> = b.order.iter().map(|(h, r)| (*h, st_rect(*h).unwrap_or(*r))).collect();
        dc.SetTarget(&pic);
        dc.BeginDraw();
        dc.PushAxisAlignedClip(
            &D2D_RECT_F { left: reg[0], top: reg[1], right: reg[2], bottom: reg[3] },
            D2D1_ANTIALIAS_MODE_ALIASED,
        );
        dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
        for (h, r) in list {
            let Some(c) = b.caps.iter().find(|c| c.hwnd == h) else { continue };
            let Some((_, bm)) = c.pic.as_ref() else { continue };
            let px = bm.GetPixelSize();
            let w = (c.size.0.min(px.width as i32)) as f32;
            let hh = (c.size.1.min(px.height as i32)) as f32;
            let (x, y) = ((r[0] - ox) as f32, (r[1] - oy) as f32);
            dc.DrawBitmap(
                bm,
                Some(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + hh }),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: hh }),
                None,
            );
        }
        dc.PopAxisAlignedClip();
        let done = dc.EndDraw(None, None);
        dc.SetTarget(None);
        if done.is_err() {
            return false;
        }
        *gpu.shot.borrow_mut() = Some((usize::MAX, pic));
    }
    true
}

/// The glass changed while no window behind it did (it moved, grew or came): the picture is laid together again
/// where the glass is now (on the redraw thread, the shared lock held).
fn st_compose_now(gpu: &Gpu, pieces: &HashMap<(usize, usize), Piece>) {
    let mut bg = BEHIND.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(b) = bg.as_mut() {
        // (only the glass that moved is drawn again: the picture is the same where the rest of it is)
        let _ = st_compose(gpu, pieces, b);
    }
}

#[cfg(test)]
mod tests {
    /// p624: shapes made at the same time are the shapes made one by one, each different one once.
    #[test]
    fn shapes_made_together_are_the_same_shapes() {
        let key = |w: f32, h: f32, r: f32| map_key(&[0.0, 0.0, w, h, r, 1.0], 8);
        let keys = [key(78.0, 78.0, 39.0), key(170.0, 78.0, 39.0), key(78.0, 78.0, 39.0), key(170.0, 170.0, 40.0)];
        let got = shapes_of(keys.iter().copied());
        assert_eq!(got.len(), 3);
        for k in keys {
            let (a, b) = (&got.iter().find(|g| g.0 == k).unwrap().1, map_data(k));
            assert!((a.cw, a.ch, a.inner()) == (b.cw, b.ch, b.inner()) && a.packed() == b.packed());
        }
        // (one alone is made where it is needed)
        assert!(shapes_of(keys[..1].iter().copied()).is_empty() && shapes_of([].into_iter()).is_empty());
    }

    /// p624: the windows with the grey tint: white words there whatever is behind them. p627: and the grey too, on every button, menu and
    /// widget of theirs, but not on the blur behind them, their lenses or the menu bar's strip.
    #[test]
    fn the_grey_tint_keeps_its_words_white() {
        let piece =
            |hwnd| Piece { hwnd, shape: [0.0; 6], style: 8, maps: None, op: 1.0, mix: 1.0, cut: [0.0; 5], gen: 0 };
        let new = |hwnd| Ink {
            hwnd,
            piece: None,
            at: [0.0; 4],
            luma: -1.0,
            light: Turn::default(),
            deep: Turn::default(),
            over: [[0.0; 3]; 3],
            grey: 0.0,
            recolour: false,
            stale: true,
            shown: false,
        };
        set_greyed(-624, true);
        assert!(greyed(-624) && ink(-624) == 0.0 && words_range(&piece(-624), (624, 1)) == 0.0);
        assert!(!greyed(-625) && words_range(&piece(-625), (625, 1)) < 0.0 && !is_grey(&piece(-625)));
        for style in 0..16u8 {
            let of = |hwnd| Piece { style, ..piece(hwnd) };
            assert_eq!(is_grey(&of(-624)), matches!(style, 8 | 9), "{style}");
            assert!(!is_grey(&of(-625)));
        }
        // (and over black its sides are not a line of light: its grey shows where it ends)
        assert_eq!(deep(-624), 0.0);
        // (without the tint the words turn where they always did)
        for luma in [0.0, 0.3, 0.5, 0.65, 0.8, 0.97] {
            let mut i = new(-625);
            i.see(luma);
            assert_eq!(i.light.now(), f32::from(u8::from(luma >= INK_ON)), "{luma}");
        }
        // (no live glass in this test: the window paints its grey itself)
        assert!(grey_painted(-624) && !grey_painted(-625));
        set_greyed(-624, false);
        assert!(!greyed(-624) && !is_grey(&piece(-624)));
        // p628: the dock has a grey of its own (p633: Apple's, less of it and lighter), and nothing else of that one
        set_dock_grey(-628, true);
        assert!(grey_of(-628) == crate::glassfx::GREY_DOCK.0 && grey_of(-625) == 0.0);
        // (over white, over the film's gold and its dark blue, and over black: as Apple's dock)
        for (behind, there) in
            [([255.0f32; 3], 229.0), ([170.0, 160.0, 150.0], 158.0), ([44.0, 50.0, 62.0], 76.0), ([0.0; 3], 39.0)]
        {
            let c = crate::glassfx::seen(behind.map(|v| v / 255.0), crate::glassfx::GREY_DOCK.0).map(|v| v * 255.0);
            let luma = c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
            assert!((luma - there).abs() < 4.5, "{behind:?}: {luma}");
        }
        assert!(!is_grey(&piece(-628)) && words_range(&piece(-628), (628, 1)) < 0.0 && !grey_painted(-628));
        // p635: in dark mode the dock is Apple's dark one, with white dots over anything; nothing else changes
        DARK.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(grey_of(-628) == crate::glassfx::GREY_DOCK_DARK.0 && grey_of(-625) == 0.0 && ink(-628) == 0.0);
        DARK.store(false, std::sync::atomic::Ordering::Relaxed);
        for (behind, there) in [(46.0f32, 52.2), (76.0, 75.0), (100.0, 89.6), (143.0, 119.4)] {
            let c = crate::glassfx::seen([behind / 255.0; 3], crate::glassfx::GREY_DOCK_DARK.0)[0] * 255.0;
            assert!((c - there).abs() < 3.5, "{behind}: {c}");
        }
        set_dock_grey(-628, false);
        assert_eq!(grey_of(-628), 0.0);
    }

    /// p625: only over something very dark has the rim a light line down its sides; it comes and goes softly, and holds still between.
    #[test]
    fn the_sides_turn_light_only_over_something_very_dark() {
        let mut i = Ink {
            hwnd: -626,
            piece: None,
            at: [0.0; 4],
            luma: -1.0,
            light: Turn::default(),
            deep: Turn::default(),
            over: [[0.0; 3]; 3],
            grey: 0.0,
            recolour: false,
            stale: true,
            shown: false,
        };
        for (luma, deep) in
            [(0.02, true), (0.13, true), (0.24, true), (0.4, false), (0.24, false), (0.6, false), (0.1, true)]
        {
            i.see(luma);
            assert_eq!(i.deep.on, deep, "{luma}");
            i.shown = true;
        }
        // (it turned back and forth within a moment: it goes on from where it was, with no jump)
        assert!(i.deep.now() > 0.8 && i.deep.since.is_some());
    }

    use super::*;

    /// The shapes of the app's glass as they are asked for: a Control Center button, a wide tile, the dock, the menu bar, the
    /// launcher's results fading down, a round button's lens and the glass wave orb's ball (screen pixels, style).
    const SHAPES: [([f32; 6], u8, &str); 7] = [
        ([0.0, 0.0, 64.0, 64.0, 32.0, 0.9], 9, "button"),
        ([0.0, 0.0, 150.0, 64.0, 24.0, 0.9], 9, "tile"),
        ([0.0, 0.0, 900.0, 72.0, 22.0, 0.9], 9, "dock"),
        ([0.0, 0.0, 1920.0, 30.0, 0.0, 0.9], 8, "bar"),
        ([0.0, 0.0, 720.0, 420.0, 26.0, 0.9], 0x20 | 7, "results"),
        ([0.0, 0.0, 40.0, 40.0, 20.0, 0.9], 6, "lens"),
        ([0.0, 0.0, 90.0, 90.0, 45.0, 0.9], 11, "ball"),
    ];

    #[test]
    fn only_glass_over_words_blurs_more_and_it_never_flickers() {
        let new = || Words { pk: (1, 0), over: false, from: 0.0, since: None, stale: true, known: false, new: false };
        // (a new piece over text blurs more at once, and is drawn again for it)
        let mut w = new();
        w.see(0.2);
        assert!(w.now() == 1.0 && w.since.is_some());
        // (one that is not over any stays as it was, and asks for nothing)
        let mut n = new();
        n.see(0.01);
        assert!(n.now() == 0.0 && n.since.is_none());
        // (between the two marks each keeps the look it has)
        w.see(0.035);
        n.see(0.035);
        assert!(w.over && !n.over);
        // (the text is gone: it goes back softly, not at once)
        w.see(0.0);
        assert!(!w.over && w.now() > 0.9);
        w.since = Instant::now().checked_sub(std::time::Duration::from_secs(1));
        assert_eq!(w.now(), 0.0);
    }

    /// p615: the stronger blur over text is laid over the glass unbent, so it must not show where the glass bends: wherever a good
    /// part of it does, the glass looks (nearly) straight through, and the outermost edge has none of it at all.
    #[test]
    fn the_middle_of_a_button_blurs_more_and_its_edge_keeps_its_bend() {
        for (sh, name) in [
            ([0.0, 0.0, 78.0, 78.0, 39.0, 0.9], "round button"),
            ([0.0, 0.0, 168.0, 78.0, 39.0, 0.9], "button"),
            ([0.0, 0.0, 168.0, 168.0, 28.0, 0.9], "tile"),
            ([0.0, 0.0, 350.0, 70.0, 26.0, 0.9], "slider"),
        ] {
            let key = map_key(&sh, 8);
            let d = map_data(key);
            let mid = mid_mask(&key, d.cw, d.ch, d.band);
            assert_eq!(mid.len(), d.mask.len(), "{name}");
            let c = ((d.ch / 2 * d.cw + d.cw / 2) * 4) as usize;
            assert!(mid[c + 3] > 240, "{name}: the middle has only {} of 255", mid[c + 3]);
            for ((k, m), o) in mid.chunks_exact(4).zip(d.mask.chunks_exact(4)).zip(d.dispf.chunks_exact(4)) {
                // (how far from right under itself it looks, in small pixels)
                let far = ((o[0] - 0.5).powi(2) + (o[1] - 0.5).powi(2)).sqrt() * d.scale;
                assert!(m[3] == 255 || k[3] == 0, "{name}: blurred more at the rim");
                assert!(far < 5.0 || k[3] == 0, "{name}: {} of 255 where it bends by {far}", k[3]);
                assert!(k[3] < 128 || far < 0.8, "{name}: {} of 255 where it still bends by {far}", k[3]);
            }
        }
    }

    #[test]
    fn nothing_of_the_glass_lies_outside_the_part_that_is_drawn() {
        for (sh, style, name) in SHAPES {
            let d = map_data(map_key(&sh, style));
            let [l, t, r, b] = d.inner();
            assert!(l >= 0.0 && t >= 0.0 && r <= d.cw as f32 && b <= d.ch as f32 && r > l && b > t, "{name}");
            for (i, px) in d.mask.chunks_exact(4).enumerate() {
                let (x, y) = ((i as u32 % d.cw) as f32, (i as u32 / d.cw) as f32);
                // (inside, and with an empty pixel between the glass and the edge wherever the picture has the room)
                let well = |v: f32, lo: f32, hi: f32, end: f32| (v > lo || lo == 0.0) && (v + 1.0 < hi || hi == end);
                assert!(px[3] == 0 || (well(x, l, r, d.cw as f32) && well(y, t, b, d.ch as f32)), "{name} {x} {y}");
            }
        }
    }

    #[test]
    fn the_small_map_holds_the_same_as_the_big_ones() {
        for (sh, style, name) in SHAPES {
            let d = map_data(map_key(&sh, style));
            let p = d.packed();
            for ((q, f), m) in p.chunks_exact(4).zip(d.dispf.chunks_exact(4)).zip(d.mask.chunks_exact(4)) {
                for i in 0..2 {
                    // (how far it looks, in small pixels: before, and as the shader reads the small map)
                    let (was, is) = ((f[i] - 0.5) * d.scale, (f32::from(q[i]) - 32768.0) / 65535.0 * d.scale);
                    assert!((was - is).abs() < 0.002, "{name}: {was} {is}");
                    // (no bend at all stays exactly none: the colours then need only one look)
                    assert!(f[i] != 0.5 || q[i] == crate::glassfx::MIDDLE, "{name}");
                }
                assert_eq!(u32::from(q[2]), u32::from(m[3]) * 257);
            }
        }
    }

    /// p617: the blur behind the Control Center: all there under the panel, then less and less, and nothing at its outer edge (no
    /// line anywhere), the same on all four sides, never bent.
    /// p630: Apple's lens, as measured on its Control Center (p634: 0.91 of a button's height in at the edge, over a band 0.275 of it wide), the
    /// same on a round button, a pill's round end and its long side, and no deeper on a big tile than on a button; straight through
    /// further in; and it never turns back on the way. A list stays a thin sheet.
    #[test]
    fn a_button_is_as_thick_a_lens_round_a_curve_as_along_a_straight_edge() {
        // how far in the glass looks at each depth, going in from the middle of the left side or of the top (screen pixels)
        let looks = |sh: [f32; 6], style: u8, down: bool| -> Vec<(f32, f32)> {
            let d = map_data(map_key(&sh, style));
            let (len, size) = if down { (d.ch, sh[3]) } else { (d.cw, sh[2]) };
            let m = (len as f32 - size / DOWN) * 0.5;
            (m.ceil() as u32..len / 2)
                .map(|i| {
                    let (x, y) = if down { (d.cw / 2, i) } else { (i, d.ch / 2) };
                    let v = d.dispf[((y * d.cw + x) * 4 + u32::from(down)) as usize] - 0.5;
                    ((i as f32 + 0.5 - m) * DOWN, v * d.scale * DOWN)
                })
                .collect()
        };
        // (the tallest a button may be before it counts as a big tile, unless the app says otherwise)
        let apple = |depth: f32| 0.91 * 56.0 * (1.0 - (depth / (0.275 * 56.0)).min(1.0)).powf(2.63);
        for (sh, down, name) in [
            ([0.0, 0.0, 56.0, 56.0, 28.0, 0.9], false, "round"),
            ([0.0, 0.0, 56.0, 56.0, 28.0, 0.9], true, "round, top"),
            ([0.0, 0.0, 156.0, 56.0, 28.0, 0.9], false, "a pill's end"),
            ([0.0, 0.0, 156.0, 56.0, 28.0, 0.9], true, "a pill's side"),
        ] {
            let all = looks(sh, 8, down);
            for (depth, look) in &all {
                assert!((look - apple(*depth)).abs() < 1.5, "{name}: {look} at {depth}, Apple's {}", apple(*depth));
            }
            assert!(all.windows(2).all(|w| w[1].1 <= w[0].1 + 0.01), "{name}: {all:?}");
        }
        let most = |sh, style| looks(sh, style, true).iter().map(|l| l.1).fold(0.0, f32::max);
        let (tile, list) = ([0.0, 0.0, 156.0, 156.0, 40.0, 0.9], [0.0, 0.0, 240.0, 300.0, 14.0, 0.9]);
        assert!(most(tile, 8) < 0.91 * 56.5 && most(tile, 8) > 30.0, "{}", most(tile, 8));
        assert!(most(list, 9) < 16.0, "{}", most(list, 9));
    }

    /// p633: the blur and the shade behind the Control Center are Apple's: what its films and stills show at each distance from the outermost
    /// buttons (points): (how much of the blur, how much of the light).
    #[test]
    fn the_blur_behind_the_control_center_fades_out_as_apples() {
        for (out, blur, light) in [
            (2.0f32, 0.87f32, 0.90f32),
            (8.0, 0.78, 0.912),
            (14.0, 0.65, 0.917),
            (20.0, 0.50, 0.921),
            (26.0, 0.34, 0.928),
            (32.0, 0.21, 0.935),
            (38.0, 0.09, 0.942),
            (44.0, 0.02, 0.948),
            (50.0, 0.0, 0.954),
            (62.0, 0.0, 0.964),
            (80.0, 0.0, 0.980),
            (98.0, 0.0, 0.989),
            (116.0, 0.0, 0.995),
        ] {
            let (all, left) = back_fade((120.0 - out) / 128.0);
            // (over a white screen, and over a black one with white behind the blur)
            let (over_white, own) = (1.0 - all + all * left, all * left);
            assert!((over_white - light).abs() < 0.013, "{out}: {over_white} of the light");
            assert!((own / light - blur).abs() < 0.10, "{out}: {} of the blur", own / light);
        }
        set_back_reach(150.0);
        let sh = [0.0, 0.0, 544.0 + 300.0, 960.0 + 300.0, 200.0, 0.002];
        let d = map_data(map_key(&sh, 10 | 0x20));
        assert!(d.shade && !d.fades, "one blur, not two");
        let at = |x: u32, y: u32| ((y * d.cw + x) * 4) as usize;
        let m = (d.cw as f32 - sh[2] / DOWN) * 0.5;
        let mid = d.ch / 2;
        // (from the outer edge in, along the middle of the left side)
        let row: Vec<(u8, u8)> = (0..d.cw / 2).map(|x| (d.mask[at(x, mid)], d.grad[at(x, mid)])).collect();
        assert!(row.windows(2).all(|w| w[0].0 <= w[1].0), "it only ever grows");
        assert!(row.windows(2).all(|w| w[1].0 - w[0].0 <= 12), "no step in it");
        let edge = (m + 150.0 / DOWN) as usize;
        assert_eq!(row[m as usize - 1], (0, 0));
        assert_eq!(row[edge + 1], (255, ((1.0 - BACK_DIM) * 255.0 + 0.5) as u8), "all of it from the panel's edge in");
        for (x, y) in [(3, 5), (60, 80), (90, 300), (200, 20)] {
            let (x2, y2) = (d.cw - 1 - x, d.ch - 1 - y);
            for (a, b) in [(x2, y), (x, y2), (x2, y2)] {
                assert_eq!(d.mask[at(x, y) + 3], d.mask[at(a, b) + 3]);
                assert_eq!(d.grad[at(x, y) + 3], d.grad[at(a, b) + 3]);
            }
        }
        // (the shader is told how much light is left, and nothing of a bend)
        let px = d.packed();
        let o = at(edge as u32 + 1, mid);
        assert_eq!((px[o], px[o + 2]), (crate::glassfx::MIDDLE, u16::MAX));
        assert!((f32::from(px[o + 1]) / 65535.0 - (1.0 - BACK_DIM)).abs() < 0.003);
    }

    /// p626: worked out for every fourth pixel, it is the same as for every one.
    #[test]
    fn the_blur_behind_a_panel_is_as_exact_as_before() {
        for (w, h, reach, rad) in
            [(822.0, 1061.0, 230.0, 264.0), (1027.5, 910.0, 287.5, 330.0), (1233.0, 1591.5, 345.0, 396.0)]
        {
            set_back_reach(reach);
            let sh = [0.0, 0.0, w, h, rad, 0.002];
            let key = map_key(&sh, 10 | 0x20);
            let d = map_data(key);
            let b = (key[5] % 10_000) as f32 / DOWN;
            let (kw, kh) = (key[0] as f32, key[1] as f32);
            let (hx, hy) = (kw * 0.5, kh * 0.5);
            let (cp, cn) = crate::gfx::smooth_corner_shape(key[2] as f32, hx.min(hy), crate::gfx::SMOOTHING);
            // (the room round it, as `map_data` has it)
            let m = (4.5 * BACK_BLUR / DOWN + 2.0).ceil().max(((d.scale * 0.5) * 1.16 + 2.0).ceil());
            assert_eq!((d.cw, d.ch), ((kw + 2.0 * m).ceil() as u32, (kh + 2.0 * m).ceil() as u32));
            let (mut off, mut worst) = (0u32, 0i32);
            for j in 0..d.ch.div_ceil(2) {
                for i in 0..d.cw.div_ceil(2) {
                    let (x, y) = (i as f32 + 0.5 - m - hx, j as f32 + 0.5 - m - hy);
                    let (a, g) = back_fade((0.5 - crate::gfx::smooth_rr_dist(x, y, hx, hy, cp, cn).0) / b);
                    let o = ((j * d.cw + i) * 4) as usize;
                    let by = (i32::from(d.mask[o]) - (a * 255.0 + 0.5) as i32)
                        .abs()
                        // (p633: what shows of the blurred picture: both of them together)
                        .max((i32::from(d.grad[o]) * i32::from(d.mask[o]) / 255 - (a * g * 255.0 + 0.5) as i32).abs());
                    off += u32::from(by > 1);
                    worst = worst.max(by);
                }
            }
            // (p633: Apple's blur ends sooner, so it is steeper: a seam of the smooth corner's own shape, one pixel in 400, shows a
            // little of what lies between two of the places worked out)
            assert!(worst <= 10 && off * 1000 < d.cw * d.ch, "{w} x {h}: {worst} at worst, {off} pixels");
        }
    }

    #[test]
    fn glass_that_does_not_fade_shows_all_of_the_strong_blur() {
        for (sh, style, name) in SHAPES {
            let d = map_data(map_key(&sh, style));
            assert_eq!(d.fades, name == "results", "{name}");
            assert!(d.fades || d.grad.iter().all(|g| *g == 255), "{name}");
        }
    }

    #[test]
    fn pictures_come_slower_only_while_nothing_behind_the_glass_changes() {
        let mut p = Pace::default();
        // (a video in the middle of the screen, 60 pictures a second)
        let mut t = 1000;
        let mut slow_at = None;
        for _ in 0..120 {
            t += 16;
            if p.seen(false, t, false) == QUIET_MS && slow_at.is_none() {
                slow_at = Some(t);
            }
        }
        assert!((1800..1900).contains(&slow_at.unwrap()));
        // the first picture with something new behind the glass: the usual rate at once
        assert_eq!(p.seen(true, t + 16, false), 0);
        assert_eq!(p.seen(false, t + 32, false), 0);
        assert_eq!(p.seen(true, t + 48, true), SAVER_MS);
        // (a change now and then is not a video: a few pictures far apart do not slow anything down)
        let mut p = Pace::default();
        for i in 0..QUIET_AFTER_N as u64 - 1 {
            assert_eq!(p.seen(false, i * 5000, false), 0);
        }
    }

    /// p622: the Liquid Glass slider: nothing changes at the clear end; from there on the blur grows without a step, a third of it by
    /// the middle, and a piece that blurs more by itself keeps its own.
    #[test]
    fn the_liquid_glass_slider_blurs_from_the_start() {
        assert_eq!(with_tint(1.7, 0.0), 1.7);
        assert!((with_tint(1.7, 1.0) - TINTED_BLUR / DOWN).abs() < 1e-5);
        // (p623: glass that blurs a lot already gets as much on top as the Control Center's; at the clear end all of it is as it was)
        for own in [5.5f32, 9.9, 14.0, 24.0] {
            let own = own / DOWN;
            assert_eq!(with_tint(own, 0.0), own);
            assert!(with_tint(own, 1.0) - own >= 8.49 / DOWN && with_tint(own, 0.65) - own > 3.5 / DOWN, "{own}");
        }
        assert!((with_tint(5.5 / DOWN, 1.0) - TINTED_BLUR / DOWN).abs() < 1e-5);
        assert!((0.30..0.40).contains(&tinted_blur(0.5)) && tinted_blur(0.1) > 0.05);
        let all: Vec<f32> = (0..=100).map(|i| tinted_blur(i as f32 / 100.0)).collect();
        assert!(all.windows(2).all(|w| w[1] > w[0] && w[1] - w[0] < 0.035));
    }

    /// p616: the results panel's blur is its own slider's alone, and with both at the same number no part of it blurs less than
    /// the launcher's bar.
    #[test]
    fn the_results_blur_as_much_as_the_bar_at_the_same_setting() {
        let was = RESULTS_BLUR.swap(0.24f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let own = piece_blur(0, 7 | 0x10 | 0x40, false);
        // p627: and with the lens (which both have) it is one and the same blur, six tenths of all of it at 24 %
        let one = GROUP_BLUR[3].swap(0.24f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let (bar, results) = (piece_blur(0, LENS | 0x30, true), piece_blur(0, LENS | 0x10, false));
        GROUP_BLUR[3].store(one, std::sync::atomic::Ordering::Relaxed);
        RESULTS_BLUR.store(was, std::sync::atomic::Ordering::Relaxed);
        assert!(bar == results && (0.58..0.64).contains(&results), "{bar} {results}");
        assert!((own - 0.24).abs() < 1e-4, "{own}");
        // (the bar 8 to 15 px, the results 14 to 24 px, by how much blur the launcher has)
        for lb in [0.0f32, 0.3, 0.6, 1.0] {
            let (bar, panel) = (0.24 * (8.0 + 7.0 * lb), own * (14.0 + 10.0 * lb));
            assert!(panel > bar && foot_blur(panel, false) > bar * 0.98, "{lb}: {bar} {panel}");
            assert!(foot_blur(panel, true) <= BLUR);
        }
    }

    /// p622: Siri's card blurs what is behind it heavily whatever its slider says (but nothing), and down to its foot; the bar goes
    /// by the launcher's slider, not by the results'.
    #[test]
    fn siris_card_blurs_heavily() {
        assert!(
            siri_card(LENS)
                && siri_card(7 | 0x40)
                && !siri_card(7 | 0x40 | 0x10)
                && !siri_card(4 | 0x40 | 0x30)
                && !siri_card(8)
        );
        let px = |v: f32, lb: f32| card_blur(v) * (SIRI_BLUR.0 + (SIRI_BLUR.1 - SIRI_BLUR.0) * lb);
        assert!(px(0.24, 0.6) > 2.5 * 0.24 * 20.0 && px(1.0, 0.6) > 1.4 * 20.0 && px(0.0, 0.6) == 0.0);
        // p628: Siri's own slider is the same up to 100 % and goes on from there, all the way to its end
        for i in 0..200 {
            let (a, b) = (i as f32 / 100.0, (i + 1) as f32 / 100.0);
            assert!(siri_blur(b) > siri_blur(a) && (a > 1.0 || siri_blur(a) == card_blur(a)), "{a}");
        }
        assert!((siri_blur(2.0) - 2.6).abs() < 1e-5 && siri_blur(2.0) > 2.0 * card_blur(2.0));
        let key = map_key(&[0.0, 0.0, 640.0, 300.0, 56.0, 0.6], 7 | 0x40);
        let m = map_data(key);
        assert!((m.blur * DOWN) > 21.9, "{}", m.blur);
        // (with the glass edge setting off, as most have it, and on)
        for way in [4, 7] {
            let mut key = key;
            key[4] = key[4] / 16 * 16 + way;
            assert!((map_data(key).blur * DOWN) > 21.9, "{way}");
        }
        let was = RESULTS_BLUR.swap(0.24f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let bar = piece_blur(0, 4 | 0x40 | 0x30, true);
        RESULTS_BLUR.store(was, std::sync::atomic::Ordering::Relaxed);
        assert!((bar - 0.24).abs() > 0.01, "{bar}");
        // p627: and Siri's panel by a slider of its own: neither the launcher's nor the bar or the Applications follow it
        let rest =
            || (piece_blur(0, 4 | 0x40 | 0x30, true), piece_blur(0, 7 | 0x40, false), piece_blur(0, 7 | 0x50, false));
        let before = rest();
        let was = GROUP_BLUR[SIRI_GROUP].swap(0.36f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let (siri, sig) = (piece_blur(0, 7 | 0x40, true), group_sig());
        GROUP_BLUR[SIRI_GROUP].store(0.0f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
        assert!(piece_blur(0, 7 | 0x40, true) == 0.0 && group_sig() != sig && rest() == before);
        GROUP_BLUR[SIRI_GROUP].store(was, std::sync::atomic::Ordering::Relaxed);
        assert!((siri - 0.6).abs() < 1e-4, "{siri}");
    }

    /// p635: Siri's panel at Apple's size: what is behind it can be read right at its edge and nowhere else, and its blur grows as Apple's does
    /// (measured in a picture and in a film of it); nothing of it bends, and a small one still has all of its blur in its middle.
    #[test]
    fn siris_blur_grows_from_the_edge_as_apples() {
        let pt = lens_scale() / DOWN;
        let (l, reach) = lens_of((0.0, 0.0), (210.0 * pt, 300.0 * pt), 39.0 * pt, LENS);
        assert!(reach == 0.0 && without_lens(LENS) == 7 | 0x40);
        let ease = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            v * v * (3.0 - 2.0 * v)
        };
        // (how wide a sharp edge is spread this deep in, points: the three pictures together)
        let at = |deep: f32| {
            let d = deep * pt;
            let (heavy, raw) = (ease((d - l.blur.0) / (l.blur.1 - l.blur.0)), ease(1.0 - d / l.near));
            let mid = (CARD_BLUR * CARD_MID).powi(2) * (1.0 - raw);
            (heavy * CARD_BLUR.powi(2) + (1.0 - heavy) * mid).sqrt()
        };
        for (deep, apples, off) in [
            (1.0, 0.5, 0.6),
            (8.0, 2.4, 0.9),
            (14.0, 3.5, 0.8),
            (21.0, 4.3, 0.6),
            (30.0, 5.3, 0.6),
            (49.0, 7.8, 0.8),
            (80.0, 9.5, 0.1),
        ] {
            assert!((at(deep) - apples).abs() < off, "{deep} points in: {} and not {apples}", at(deep));
        }
        let (s, _) = lens_of((0.0, 0.0), (40.0 * pt, 20.0 * pt), 20.0 * pt, LENS);
        assert!(s.blur.1 <= 20.0 * pt + 0.01);
    }

    /// p633: the launcher's lens at Apple's own size, measured in 14 places of three pictures against the wallpaper that is really behind them:
    /// its edge looks 14 points in and the bend is gone 42 points in, the button's less, as it is thinner; one even blur right from the edge;
    /// only the search bar lets a nearly sharp picture through at its foot, and does not bend there; and where it cannot be made there is the
    /// glass from before.
    #[test]
    fn the_launchers_lens_is_as_thick_as_apples() {
        let pt = lens_scale() / DOWN;
        let of = |w: f32, h: f32, r: f32| lens_of((0.0, 0.0), (w * 0.5 * pt, h * 0.5 * pt), r * pt, LENS | 0x10);
        for (w, h, r) in [(518.0, 92.0, 46.0), (518.0, 400.0, 33.0), (840.0, 536.0, 33.0)] {
            let (l, reach) = of(w, h, r);
            assert!((reach / pt - 14.0).abs() < 0.1 && (l.band / pt - 42.1).abs() < 0.1, "{w} x {h}");
            assert!(l.blur.0 < l.blur.1 && l.blur.1 < 0.0 && l.clear == 0.0, "{w} x {h}");
        }
        let (b, reach) = of(147.0, 44.5, 22.25);
        assert!((reach / pt - 11.6).abs() < 0.1 && b.band / pt < 35.0);
        let (bar, _) = lens_of((0.0, 0.0), (260.0 * pt, 43.5 * pt), 43.5 * pt, LENS | 0x30);
        assert!(bar.foot == 0.0 && bar.clear == LENS_CLEAR);
        for (has, was) in
            [(LENS | 0x30, 0x77), (LENS | 0x10, 0x57), (LENS | 0x20 | 0x80, 0xE7), (8, 8), (7 | 0x40, 7 | 0x40)]
        {
            assert_eq!(without_lens(has), was);
            let sh = [0.0, 0.0, 720.0, 420.0, 26.0, 0.9];
            assert_eq!(map_key(&sh, has), map_key(&sh, was));
        }
        assert!(!siri_card(LENS | 0x30) && !words_on(LENS) && !frost_on(LENS));
        // (one ruler is enough for the largest piece on a screen three times as dense)
        assert!(840.0 * 1.165 * 3.0 / DOWN + 2.0 * 3.0 * LENS_BLUR * 3.0 / DOWN < RULER);
    }

    /// p622: the glass bends right up to its edge, the most there, and never turns back.
    #[test]
    fn the_bend_goes_up_to_the_edge() {
        for curve in [CLEAR_CURVE, SHEET_EDGE.1] {
            assert_eq!(clear_pull(0.0, 12.0, curve), 1.0);
            assert_eq!(clear_pull(-3.0, 12.0, curve), 1.0);
            assert_eq!(clear_pull(12.0, 12.0, curve), 0.0);
            let all: Vec<f32> = (0..=48).map(|i| clear_pull(i as f32 * 0.25, 12.0, curve)).collect();
            assert!(all.windows(2).all(|w| w[1] < w[0]), "{all:?}");
        }
    }

    /// p622: each button of the Control Center has its own words' colour: the one the point is in, never another window's.
    #[test]
    fn a_button_goes_by_what_is_behind_itself() {
        let ink = |hwnd, piece, at| Ink {
            hwnd,
            piece,
            at,
            luma: -1.0,
            light: Turn::default(),
            deep: Turn::default(),
            over: [[0.0; 3]; 3],
            grey: 0.0,
            recolour: false,
            stale: true,
            shown: false,
        };
        let of = |hwnd, piece| (hwnd, piece, (0, 0), [0.0; 4]);
        let mut all = [
            ink(7, None, [0.0; 4]),
            ink(7, Some(1), [0.0, 0.0, 100.0, 50.0]),
            ink(7, Some(2), [0.0, 60.0, 100.0, 50.0]),
            ink(9, Some(1), [0.0, 0.0, 300.0, 300.0]),
        ];
        let looked = [of(7, None), of(7, Some(1)), of(7, Some(2)), of(9, Some(1))];
        inks_seen(&mut all, &looked, &[0.5, 0.1, 0.9, 1.0]);
        let at = |all: &[Ink], x, y| nearest_ink(all, 7, x, y).map(|i| i.light.now());
        // white words on the dark one, dark words on the light one, at once
        assert_eq!(at(&all, 50.0, 25.0), Some(0.0));
        assert_eq!(at(&all, 50.0, 85.0), Some(1.0));
        // (its window is told, also of the one that stays white)
        assert!(all[1].light.since.is_some() && all[2].light.since.is_some());
        // (between two buttons: none of them, so the window's)
        assert_eq!(at(&all, 50.0, 55.0), None);
        assert_eq!(at(&all, -1.0, -1.0), None);
        // something light comes behind the first alone: it turns, with no jump, and the other stays
        inks_seen(&mut all, &[of(7, Some(1))], &[0.8]);
        assert!(all[1].light.on && all[1].light.now() < 0.1 && all[2].light.on);
    }

    /// p620: the words on none of the Control Center's buttons go by all of them, and hold still near the line between the two.
    #[test]
    fn a_group_of_buttons_has_one_look() {
        let ink = |hwnd, piece, w: f32| Ink {
            hwnd,
            piece,
            at: [0.0, 0.0, w, 50.0],
            luma: -1.0,
            light: Turn::default(),
            deep: Turn::default(),
            over: [[0.0; 3]; 3],
            grey: 0.0,
            recolour: false,
            stale: true,
            shown: false,
        };
        let of = |hwnd, piece| (hwnd, piece, (0, 0), [0.0; 4]);
        let mut all = [ink(7, None, 0.0), ink(7, Some(0), 300.0), ink(7, Some(1), 100.0), ink(9, None, 0.0)];
        let look = |all: &[Ink], hwnd| all.iter().find(|i| i.hwnd == hwnd && i.piece.is_none()).unwrap().light.on;
        // a wide button over something dark and a small one over white: white words on both (the window's own reading, of its
        // biggest piece, is not what counts)
        inks_seen(&mut all, &[of(7, None), of(9, None), of(7, Some(0)), of(7, Some(1))], &[0.9, 1.0, 0.1, 1.0]);
        assert!((together(&all, 7).unwrap() - 0.325).abs() < 1e-5);
        assert!(!look(&all, 7) && look(&all, 9));
        // the wide one alone is looked at again: light now, so both turn
        inks_seen(&mut all, &[of(7, Some(0))], &[0.8]);
        assert!(look(&all, 7) && all[0].light.now() < 0.1, "on its way there, no jump");
        // a little darker again: it stays as it is
        inks_seen(&mut all, &[of(7, Some(0))], &[0.28]);
        assert!(look(&all, 7));
        inks_seen(&mut all, &[of(7, Some(0))], &[0.1]);
        assert!(!look(&all, 7));
        // no buttons: the window goes by itself
        assert!(together(&all, 9).is_none());
    }

    /// The maps of those shapes in files, for measuring the shader (only when asked for: GLASS_DUMP is the folder).
    #[test]
    fn dump_the_maps() {
        let Some(dir) = std::env::var_os("GLASS_DUMP").map(std::path::PathBuf::from) else { return };
        for (sh, style, name) in SHAPES {
            let d = map_data(map_key(&sh, style));
            let mut v: Vec<u8> = Vec::new();
            for n in [d.cw, d.ch] {
                v.extend(n.to_le_bytes());
            }
            for f in d.inner().into_iter().chain([d.scale, d.rainbow, d.blur, d.sat]) {
                v.extend(f.to_le_bytes());
            }
            d.dispf.iter().for_each(|f| v.extend(f.to_le_bytes()));
            v.extend(&d.mask);
            d.packed().iter().for_each(|f| v.extend(f.to_le_bytes()));
            std::fs::write(dir.join(format!("{name}.map")), v).unwrap();
        }
    }
}
