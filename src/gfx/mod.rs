//! Rendering layer: Direct3D 11 device + Direct2D + DirectWrite + WIC.
//!
//! `Gfx` owns the long-lived device objects, `Res` caches device dependent
//! resources (brushes, text formats, bitmaps) across frames and `Painter`
//! is the immediate drawing API handed to the UI each frame.

pub mod folder_icon;
pub mod glass_sky;
pub mod icons;
pub mod image;
mod pack;

use std::collections::HashMap;
use std::mem::ManuallyDrop;

use windows::core::{Interface, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_numerics::{Matrix3x2, Vector2};

pub use icons::Icon;
pub use image::ImageData;

use crate::util::{utf16, wide, Color, Rect};

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

pub struct Gfx {
    pub d3d: ID3D11Device,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub fonts: FontNames,
    /// p634: the letters the app brings along (`own_letters`); None where Windows cannot take them.
    pub letters: Option<IDWriteFontCollection>,
    /// p634: how letters are put on the screen (`plain_ink`).
    ink: Option<IDWriteRenderingParams>,
}

#[derive(Clone, Debug)]
pub struct FontNames {
    pub text: Vec<u16>,
    pub display: Vec<u16>,
    pub icons: Vec<u16>,
    pub mono: Vec<u16>,
    /// Handwriting face for the unlock "Hello".
    pub script: Vec<u16>,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        unsafe {
            let d3d = create_d3d_device()?;
            let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&opts))?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = pick_fonts(&dwrite);
            let letters = own_letters(&dwrite);
            if letters.is_some() {
                fonts.text = wide(OWN_LETTERS);
                fonts.display = wide(OWN_LETTERS);
            }
            let ink = plain_ink(&dwrite);
            Ok(Self { d3d, d2d_factory, d2d_device, dwrite, fonts, letters, ink })
        }
    }

    /// Give driver scratch memory back once rendering goes idle. On laptops
    /// with integrated GPUs this memory is charged to the process.
    pub fn trim(&self) {
        unsafe {
            self.d2d_device.ClearResources(0);
            if let Ok(d) = self.d3d.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>() {
                d.Trim();
            }
        }
    }

    /// Recreate the GPU devices after a device-lost error.
    pub fn recreate_devices(&mut self) -> Result<()> {
        unsafe {
            let d3d = create_d3d_device()?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            self.d2d_device = self.d2d_factory.CreateDevice(&dxgi)?;
            self.d3d = d3d;
        }
        Ok(())
    }
}

unsafe fn create_d3d_device() -> Result<ID3D11Device> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
        D3D_FEATURE_LEVEL_9_3,
    ];
    let mut dev = None;
    let hr = D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut dev),
        None,
        None,
    );
    if hr.is_err() || dev.is_none() {
        // Fall back to the WARP software rasterizer (VMs, broken drivers).
        dev = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
    }
    Ok(dev.unwrap())
}

/// p634: the family name of the letters below.
const OWN_LETTERS: &str = "Notch Inter";
/// p634: the app's own letters, so words look the same on every PC (before, only a PC with Inter on it had letters close
/// to Apple's; the others had Segoe). They are cut from Inter (rsms.me/inter, Open Font License, see assets/inter/OFL.txt):
/// of all its weights and optical sizes the ones that lie closest to Apple's letters, measured on 21 words in seven of its
/// pictures. At these cuts a word of Apple's 13 pt is 13 pt here too.
static LETTERS: [&[u8]; 5] = [
    include_bytes!("../assets/inter/Light.ttf"),
    include_bytes!("../assets/inter/Regular.ttf"),
    include_bytes!("../assets/inter/Medium.ttf"),
    include_bytes!("../assets/inter/SemiBold.ttf"),
    include_bytes!("../assets/inter/Bold.ttf"),
];

/// A font collection with just `LETTERS` in it, read straight from the app (nothing is copied or put on the PC).
unsafe fn own_letters(dwrite: &IDWriteFactory) -> Option<IDWriteFontCollection> {
    let f: IDWriteFactory5 = dwrite.cast().ok()?;
    let loader = f.CreateInMemoryFontFileLoader().ok()?;
    f.RegisterFontFileLoader(&loader).ok()?;
    let all = f.CreateFontSetBuilder().ok()?;
    for l in LETTERS {
        // (with an owner named, the letters stay where they are; without one they are copied)
        let file = loader.CreateInMemoryFontFileReference(&f, l.as_ptr().cast(), l.len() as u32, &f).ok()?;
        all.AddFontFile(&file).ok()?;
    }
    let set = all.CreateFontSet().ok()?;
    let c: IDWriteFontCollection = f.CreateFontCollectionFromFontSet(&set).ok()?.cast().ok()?;
    let (mut i, mut found, w) = (0u32, BOOL(0), wide(OWN_LETTERS));
    c.FindFamilyName(PCWSTR(w.as_ptr()), &mut i, &mut found).ok()?;
    found.as_bool().then_some(c)
}

/// p634: letters are laid down as they are, smooth up and down too. (Windows adds its own contrast to them, which makes
/// dark words heavier than light ones; Apple's are the same shape on both.)
unsafe fn plain_ink(dwrite: &IDWriteFactory) -> Option<IDWriteRenderingParams> {
    let f: IDWriteFactory1 = dwrite.cast().ok()?;
    f.CreateCustomRenderingParams(
        1.0,
        0.0,
        0.0,
        0.0,
        DWRITE_PIXEL_GEOMETRY_FLAT,
        DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
    )
    .ok()?
    .cast()
    .ok()
}

/// p634: Apple sets its letters closer together the bigger they are: how much for letters of `pt` of its points, as a part
/// of the letter size (measured on the same words).
pub fn spacing(pt: f32) -> f32 {
    const AT: [(f32, f32); 6] =
        [(11.0, 0.0), (13.0, 0.004), (15.0, -0.009), (17.0, -0.016), (22.0, -0.024), (44.0, 0.0)];
    let i = AT.partition_point(|a| a.0 <= pt);
    if i == 0 || i == AT.len() {
        return AT[i.min(AT.len() - 1)].1;
    }
    let ((a, x), (b, y)) = (AT[i - 1], AT[i]);
    x + (y - x) * (pt - a) / (b - a)
}

fn pick_fonts(dwrite: &IDWriteFactory) -> FontNames {
    let exists = |name: &str| -> bool {
        unsafe {
            let mut coll = None;
            if dwrite.GetSystemFontCollection(&mut coll, false).is_err() {
                return false;
            }
            let Some(coll) = coll else { return false };
            let mut idx = 0u32;
            let mut found = BOOL(0);
            let w = wide(name);
            coll.FindFamilyName(PCWSTR(w.as_ptr()), &mut idx, &mut found).is_ok() && found.as_bool()
        }
    };
    let first = |cands: &[&str]| -> Vec<u16> {
        for c in cands {
            if exists(c) {
                return wide(c);
            }
        }
        wide(cands[cands.len() - 1])
    };
    FontNames {
        text: first(&["Inter", "Segoe UI Variable Text", "Segoe UI"]),
        display: first(&["Inter", "Segoe UI Variable Display", "Segoe UI"]),
        icons: first(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
        mono: first(&["Cascadia Mono", "Consolas"]),
        script: first(&["Segoe Script", "Ink Free", "Lucida Handwriting", "Brush Script MT", "Segoe UI"]),
    }
}

// ---------------------------------------------------------------------------
// Text styles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Font {
    Text,
    Display,
    #[allow(dead_code)]
    Icons,
    Mono,
    Script,
    /// The hello's font: `[greeting] font` when set (see `set_hello_font`).
    Hello,
    /// The Glass clock widget's font (see `set_clock_font`).
    Clock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug)]
pub struct TextStyle {
    pub size: f32,
    pub weight: u16,
    pub color: Color,
    pub font: Font,
    pub align: Align,
    pub valign: Align,
    pub wrap: bool,
    /// p635: from one line to the next (0: as the letters have it).
    pub lead: f32,
}

impl TextStyle {
    pub fn new(size: f32, color: Color) -> Self {
        Self {
            size,
            weight: 400,
            color,
            font: Font::Text,
            align: Align::Start,
            valign: Align::Center,
            wrap: false,
            lead: 0.0,
        }
    }
    pub fn lead(mut self, line: f32) -> Self {
        self.lead = line;
        self
    }
    pub fn weight(mut self, w: u16) -> Self {
        self.weight = w;
        self
    }
    pub fn semibold(self) -> Self {
        self.weight(600)
    }
    pub fn medium(self) -> Self {
        self.weight(500)
    }
    pub fn display(mut self) -> Self {
        self.font = Font::Display;
        self
    }
    pub fn mono(mut self) -> Self {
        self.font = Font::Mono;
        self
    }
    pub fn hello_font(mut self) -> Self {
        self.font = Font::Hello;
        self
    }
    pub fn script(mut self) -> Self {
        self.font = Font::Script;
        self
    }
    pub fn clock_font(mut self) -> Self {
        self.font = Font::Clock;
        self
    }
    pub fn center(mut self) -> Self {
        self.align = Align::Center;
        self
    }
    pub fn right(mut self) -> Self {
        self.align = Align::End;
        self
    }
    pub fn top(mut self) -> Self {
        self.valign = Align::Start;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
    pub fn color(mut self, c: Color) -> Self {
        self.color = c;
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FmtKey {
    font: Font,
    /// Hash of the chosen family for `Font::Hello` (0 otherwise), so a changed setting gets a new format.
    family: u64,
    size_x100: u32,
    weight: u16,
}

/// Cache key of a finished text layout: the text (hashed), the font and the box it was laid out in.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LKey {
    text: u64,
    len: u32,
    fmt: FmtKey,
    w: i32,
    h: i32,
    align: u8,
    valign: u8,
    wrap: bool,
    /// p634: the space between letters, in thousandths of a unit.
    space: i32,
}

struct Fmt {
    format: IDWriteTextFormat,
    ellipsis: Option<IDWriteInlineObject>,
}

struct CachedBitmap {
    brush: ID2D1BitmapBrush1,
    w: u32,
    h: u32,
    last_used: u64,
}

// ---------------------------------------------------------------------------
// Resource cache (bound to the D2D device)
// ---------------------------------------------------------------------------

pub struct Res {
    dc: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    formats: HashMap<FmtKey, Fmt>,
    /// Finished text layouts with (width, height, last frame used): the same text in the same
    /// box is laid out once, not on every frame.
    layouts: HashMap<LKey, (IDWriteTextLayout, f32, f32, u64, Option<EndFade>)>,
    bitmaps: HashMap<u64, CachedBitmap>,
    tnum: Option<IDWriteTypography>,
    shadow: Option<ID2D1Bitmap1>,
    /// The same shadow with squircle corners (the Alcove notch's shape).
    shadow_sq: Option<ID2D1Bitmap1>,
    /// p554: a wide, soft shadow (the launcher's), filled inside
    shadow_wide: Option<ID2D1Bitmap1>,
    /// p627: soft shadows by their shape (half units: wide, high, round, soft), the last few.
    shadows: Vec<([i32; 4], ID2D1Bitmap1)>,
    /// The soft shade behind small words on clear glass (see `Painter::shade`).
    text_shade: Option<ID2D1Bitmap1>,
    /// Tessellated shapes kept on the GPU (see `Painter::fill_cached`).
    realizations: std::cell::RefCell<HashMap<(RKey, u8), (ID2D1GeometryRealization, u64)>>,
    /// Glass rims worked out once per corner (see `Painter::glass_rim`): the picture, its size, where its middle is,
    /// how far it reaches outside the shape, and the frame it was last used.
    bevels: std::cell::RefCell<BevelCache>,
    /// p625: the light under the pointer (see `Painter::glow_rounded`): one small picture, made when it is first needed.
    shine: std::cell::RefCell<Option<(ID2D1BitmapBrush1, RimPic)>>,
    /// The spare picture and the blur for `Painter::frost_under` (the blur belongs to the drawing it was made on).
    frost: Option<(u32, u32, ID2D1Bitmap1)>,
    frost_fx: Option<(ID2D1DeviceContext, ID2D1Effect)>,
    /// p565: the bend of `Painter::lens_under` (it belongs to the drawing it was made on), and its maps, kept by their
    /// size, where the lens's middle is in them and its radius (all in quarter px).
    lens_fx: Option<(ID2D1DeviceContext, ID2D1Effect)>,
    lens_maps: Vec<((u32, u32, u32, u32, u32), ID2D1Bitmap1)>,
    frame: u64,
    /// The fade masks and the full-strip rectangle used by `bake_band`, made once per strip height.
    band_mask: Option<(u32, Vec<ID2D1LinearGradientBrush>)>,
    band_geo: Option<((u32, u32), ID2D1Geometry)>,
    /// Glass pictures that are no longer shown, kept to be filled again instead of allocating a new
    /// one for every rebuild (see `rim_pic`).
    rim_pool: RimPool,
    /// Text whose middle lies below this height (logical units) is over the see-through glass at the
    /// bottom of the notch, and gets a thin dark outline so it stays readable (None = no outline).
    halo_y: Option<f32>,
    /// Real Gaussian blurs (see `gauss_pass`), and the two spare pictures text is blurred in.
    true_blur: bool,
    tb: Option<(u32, u32, ID2D1Bitmap1, ID2D1Bitmap1)>,
    /// p622: a long list drawn once (see `Painter::keep`): what it shows, its size in pixels, and the picture.
    kept: Option<(u64, u32, u32, ID2D1Bitmap1)>,
}

/// Spare glass pictures: (width, height of the picture, the picture).
type RimPool = std::sync::Arc<std::sync::Mutex<Vec<(u32, u32, ID2D1Bitmap1)>>>;

/// Cache key for a realized shape: kind + quantized dimensions.
pub type RKey = (u8, i32, i32, i32, i32);

/// p593: how smooth every corner in the app is (Apple's continuous corners): 0 is a plain circular corner, 1 the
/// full smoothing. Measured from the user's reference icon: its corners fit 60% smoothing to within a tenth of a px.
pub const SMOOTHING: f32 = 0.6;

/// p593: the reach along each edge and the superellipse power of a smooth corner of radius `rad` with `room` px
/// of edge to reach into (half the shorter side) at smoothing `sm`: |x/p|^n + |y/p|^n = 1 follows the continuous
/// corner to about 1% of its radius. For shapes worked out pixel by pixel (the glass maps and rims), so their
/// edge lies on the drawn outline. A capsule (no room) stays a circle.
pub fn smooth_corner_shape(rad: f32, room: f32, sm: f32) -> (f32, f32) {
    let rad = rad.min(room).max(0.0);
    if rad <= 0.01 {
        return (0.0, 2.0);
    }
    let s = sm.clamp(0.0, 1.0).min((room / rad - 1.0).max(0.0));
    (((1.0 + s) * rad).min(room), 2.0 + 2.55 * s)
}

/// p627: how smooth the long sides of a shape with round ends (a pill) are where they run into those ends: Apple's wide buttons take a little
/// longer over it than its tiles do (within 0.07 of a point of its outline; with the 0.6 of a tile 0.16 off).
pub const PILL_SMOOTHING: f32 = 0.7;

/// The smoothing of the longer side of a shape, with `sm` where there is room for all of it and `short` radii of room on the shorter side.
fn long_smoothing(sm: f32, short: f32) -> f32 {
    if sm <= 0.01 {
        return sm;
    }
    (sm * (1.0 + (PILL_SMOOTHING / SMOOTHING - 1.0) * (1.0 - (short / sm).clamp(0.0, 1.0)))).min(1.0)
}

/// p627: a shape with round ends (a pill) is round only down its short sides: along the long ones Apple's edge starts to curve 0.7 of the
/// radius sooner (`PILL_SMOOTHING`), and runs into the same half circle. That edge lies this far inside the plain pill's (in
/// radii, `t` radii from the end), and how steeply it goes there. Read off the outlines of Apple's wide buttons: 0.6 points at most on
/// one 78 tall, right where the light goes round.
fn pill_edge(t: f32) -> (f32, f32) {
    let u = ((t - 0.883) / 0.213).tanh();
    let s = 1.0 - u * u;
    (0.0173 * s, -0.162 * s * u)
}

/// p593: the signed distance from (`x`, `y`) (from the middle of the shape) to the edge of a rectangle of half sizes
/// `hx`, `hy` with smooth corners of reach `p` and power `n` (see `smooth_corner_shape`): negative inside. Also the
/// outward normal there, and how far round the corner the point is (0 on a straight side, 1 at the corner's middle).
pub fn smooth_rr_dist(x: f32, y: f32, hx: f32, hy: f32, p: f32, n: f32) -> (f32, f32, f32, f32) {
    let o = same_rr_dist(x, y, hx, hy, p, n);
    // p627: with no room for all of the smoothing on its short side, but more on the long one: see `pill_edge`
    let (short, long) = (hx.min(hy), hx.max(hy));
    if p < short - 0.01 || long < short + 0.01 || p <= 0.01 {
        return o;
    }
    let (k, rad) = pill_part(short, long, p, n);
    let t = (long - if hx > hy { x.abs() } else { y.abs() }) / rad;
    if k <= 0.0 || t > 1.7 {
        return o;
    }
    let (off, slope) = pill_edge(t);
    let (d, nx, ny, c) = o;
    let across = if hx > hy { ny.abs() } else { nx.abs() };
    let (d, tilt) = (d + k * off * rad * across, -k * slope * across);
    let (nx, ny) = if hx > hy { (nx + x.signum() * tilt, ny) } else { (nx, ny + y.signum() * tilt) };
    let l = (nx * nx + ny * ny).sqrt().max(1e-6);
    (d, nx / l, ny / l, c)
}

/// p627: how much of `pill_edge` there is on the long sides of a shape of half sizes `short` and `long` whose corners are (`p`, `n`), and the
/// radius of its ends.
pub fn pill_part(short: f32, long: f32, p: f32, n: f32) -> (f32, f32) {
    if p < short - 0.01 || long < short + 0.01 || p <= 0.01 {
        return (0.0, 1.0);
    }
    let s = (n - 2.0) / 2.55;
    let rad = p / (1.0 + s);
    let room = (long / rad - 1.0).clamp(0.0, long_smoothing(SMOOTHING, s));
    ((room * room - s * s) / (PILL_SMOOTHING * PILL_SMOOTHING), rad)
}

/// The same with every corner alike on both its sides.
fn same_rr_dist(x: f32, y: f32, hx: f32, hy: f32, p: f32, n: f32) -> (f32, f32, f32, f32) {
    let (qx, qy) = (x.abs() - (hx - p), y.abs() - (hy - p));
    if qx > 0.0 && qy > 0.0 && p > 0.01 {
        let dist = (qx * qx + qy * qy).sqrt().max(1e-4);
        let (ax, ay) = ((qx / p).max(1e-4), (qy / p).max(1e-4));
        let (d, gx, gy) = if (n - 2.0).abs() < 0.01 {
            (dist - p, qx, qy)
        } else {
            let f = ax.powf(n) + ay.powf(n);
            (dist * (1.0 - f.powf(-1.0 / n)), ax.powf(n - 1.0), ay.powf(n - 1.0))
        };
        let gl = (gx * gx + gy * gy).sqrt().max(1e-6);
        (d, x.signum() * gx / gl, y.signum() * gy / gl, (2.0 * qx * qy / (dist * dist)).clamp(0.0, 1.0))
    } else if qx > qy {
        (qx - p, x.signum(), 0.0, 0.0)
    } else {
        (qy - p, 0.0, y.signum(), 0.0)
    }
}

/// p627: one half of a smooth corner of radius `rad`, from the edge it reaches `p` along at smoothing `s` to the round part: the points of
/// its curve, each as far along the edge and as far in from it.
fn corner_half(rad: f32, s: f32, p: f32) -> [(f32, f32); 4] {
    let arc = 90.0 * (1.0 - s);
    let arc_len = (arc * 0.5).to_radians().sin() * rad * std::f32::consts::SQRT_2;
    let p34 = rad * ((90.0 - arc) * 0.25).to_radians().tan();
    let beta = (45.0 * s).to_radians();
    let c = p34 * beta.cos();
    let d = c * beta.tan();
    let b = ((p - arc_len - c - d) / 3.0).max(0.0);
    [(p, 0.0), (p - 2.0 * b, 0.0), (p - 3.0 * b, 0.0), (p - 3.0 * b - c, d)]
}

/// p593: one smooth corner (as `PathBuilder::smooth_outline` draws it) as points, in the corner's own frame: from
/// (`p`, 0) on the first edge to (0, `p`) on the second, `p` how far along each edge it reaches.
fn smooth_corner_points(rad: f32, s: f32, p: f32) -> Vec<(f32, f32)> {
    let arc = 90.0 * (1.0 - s);
    let arc_len = (arc * 0.5).to_radians().sin() * rad * std::f32::consts::SQRT_2;
    let alpha = (90.0 - arc) * 0.5;
    let p34 = rad * (alpha * 0.5).to_radians().tan();
    let beta = 45.0 * s;
    let c = p34 * beta.to_radians().cos();
    let d = c * beta.to_radians().tan();
    let b = ((p - arc_len - c - d) / 3.0).max(0.0);
    let a = 2.0 * b;
    let cubic = |out: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)| {
        for i in 1..=10 {
            let t = i as f32 / 10.0;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            out.push((w0 * p0.0 + w1 * p1.0 + w2 * p2.0 + w3 * p3.0, w0 * p0.1 + w1 * p1.1 + w2 * p2.1 + w3 * p3.1));
        }
    };
    let mut pts = vec![(p, 0.0)];
    let e1 = (p - a - b - c, d);
    let e2 = (d, p - a - b - c);
    cubic(&mut pts, (p, 0.0), (p - a, 0.0), (p - a - b, 0.0), e1);
    if s < 0.999 {
        let (a0, a1) = ((e1.1 - rad).atan2(e1.0 - rad), (e2.1 - rad).atan2(e2.0 - rad));
        for i in 1..=12 {
            let an = a0 + (a1 - a0) * i as f32 / 12.0;
            pts.push((rad + rad * an.cos(), rad + rad * an.sin()));
        }
    }
    cubic(&mut pts, e2, (0.0, p - a - b), (0.0, p - a), (0.0, p));
    pts
}

/// The dashes of a rounded-rectangle outline as little quads (`half` = half the line width). The
/// dash count is rounded so the pattern closes evenly instead of ending in a stub. p593: round Apple's smooth corners
/// (`sm` their smoothing; 0 for plain round ones), as the shape they go round is drawn.
fn dash_quads(w: f32, h: f32, rad: f32, sm: f32, dash: f32, gap: f32, half: f32) -> Vec<[(f32, f32); 4]> {
    let rad = rad.min(w * 0.5).min(h * 0.5).max(0.0);
    // the outline as points, clockwise from the top edge
    let budget = w.min(h) * 0.5;
    let s = if rad > 0.01 { sm.clamp(0.0, 1.0).min((budget / rad - 1.0).max(0.0)) } else { 0.0 };
    let p = ((1.0 + s) * rad).min(budget);
    let corner = if rad > 0.01 { smooth_corner_points(rad, s, p) } else { vec![(0.0, 0.0)] };
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(4 * corner.len() + 1);
    for &(u, v) in &corner {
        pts.push((w - u, v));
    }
    for &(u, v) in &corner {
        pts.push((w - v, h - u));
    }
    for &(u, v) in &corner {
        pts.push((u, h - v));
    }
    for &(u, v) in &corner {
        pts.push((v, u));
    }
    pts.push(pts[0]);
    let mut acc = Vec::with_capacity(pts.len());
    let mut total = 0.0f32;
    acc.push(0.0);
    for k in 1..pts.len() {
        let (dx, dy) = (pts[k].0 - pts[k - 1].0, pts[k].1 - pts[k - 1].1);
        total += (dx * dx + dy * dy).sqrt();
        acc.push(total);
    }
    if total < dash + gap {
        return Vec::new();
    }
    let n = (total / (dash + gap)).round().max(1.0) as usize;
    let step = total / n as f32;
    let at = |s: f32| -> (f32, f32) {
        let s = s.rem_euclid(total);
        let k = acc.partition_point(|&v| v < s).clamp(1, pts.len() - 1);
        let l = (acc[k] - acc[k - 1]).max(1e-6);
        let t = ((s - acc[k - 1]) / l).clamp(0.0, 1.0);
        (pts[k - 1].0 + (pts[k].0 - pts[k - 1].0) * t, pts[k - 1].1 + (pts[k].1 - pts[k - 1].1) * t)
    };
    (0..n)
        .map(|i| {
            let s0 = i as f32 * step + (step - dash) * 0.5;
            let (p0, p1) = (at(s0), at(s0 + dash));
            let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
            let l = (dx * dx + dy * dy).sqrt().max(1e-4);
            let (nx, ny) = (-dy / l * half, dx / l * half);
            [(p0.0 + nx, p0.1 + ny), (p1.0 + nx, p1.1 + ny), (p1.0 - nx, p1.1 - ny), (p0.0 - nx, p0.1 - ny)]
        })
        .collect()
}

/// Quantize to 1/4 DIP so nearly identical shapes share one realization.
pub fn q(v: f32) -> i32 {
    (v * 4.0).round() as i32
}

pub fn uq(v: i32) -> f32 {
    v as f32 * 0.25
}

impl Res {
    pub fn new(gfx: &Gfx) -> Result<Self> {
        unsafe {
            let dc = gfx.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let brush = dc.CreateSolidColorBrush(&d2c(Color::white(1.0)), None)?;
            let tnum = gfx.dwrite.CreateTypography().ok();
            if let Some(t) = &tnum {
                let _ = t.AddFontFeature(DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                });
            }
            Ok(Self {
                dc,
                brush,
                formats: HashMap::new(),
                layouts: HashMap::new(),
                bitmaps: HashMap::new(),
                tnum,
                shadow: None,
                shadow_sq: None,
                shadow_wide: None,
                shadows: Vec::new(),
                text_shade: None,
                realizations: std::cell::RefCell::new(HashMap::new()),
                bevels: std::cell::RefCell::new(HashMap::new()),
                shine: std::cell::RefCell::new(None),
                frost: None,
                frost_fx: None,
                lens_fx: None,
                lens_maps: Vec::new(),
                frame: 0,
                band_mask: None,
                band_geo: None,
                rim_pool: RimPool::default(),
                halo_y: None,
                true_blur: true,
                tb: None,
                kept: None,
            })
        }
    }

    /// Set where the see-through glass begins for the text that is drawn next (see `halo_y`).
    pub fn set_halo(&mut self, y: Option<f32>) {
        self.halo_y = y;
    }

    /// Drop one cached picture (its id is not used again).
    pub fn forget(&mut self, id: u64) {
        self.bitmaps.remove(&id);
    }

    /// Drop cached bitmaps that are not used right now (they are re-uploaded on demand).
    pub fn trim_bitmaps(&mut self) {
        // after a while with nothing on screen, give back everything that can be rebuilt on demand
        self.layouts.clear();
        self.realizations.borrow_mut().clear();
        self.bevels.borrow_mut().clear();
        // (p627: and what they were made from)
        BEVELS.with(|b| *b.borrow_mut() = Vec::new());
        *self.shine.borrow_mut() = None;
        self.frost = None;
        self.frost_fx = None;
        self.lens_fx = None;
        self.lens_maps.clear();
        if let Ok(mut pool) = self.rim_pool.lock() {
            pool.clear();
        }
        let f = self.frame;
        self.bitmaps.retain(|_, b| f.saturating_sub(b.last_used) < 2);
    }

    /// Called once per frame; evicts bitmaps unused for a while.
    pub fn end_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        if f.is_multiple_of(120) {
            self.bitmaps.retain(|_, b| f - b.last_used < 300);
            self.layouts.retain(|_, l| f - l.3 < 120);
            self.realizations.borrow_mut().retain(|_, r| f - r.1 < 300);
            self.bevels.borrow_mut().retain(|_, b| f - b.4 < 300);
        }
    }

    fn format(&mut self, gfx: &Gfx, font: Font, size: f32, weight: u16) -> Option<&Fmt> {
        // degenerate sizes happen mid-animation; DirectWrite rejects them
        if !(1.0..2000.0).contains(&size) {
            return None;
        }
        let family = match font {
            Font::Hello => hello_font_hash(),
            Font::Clock => clock_font_hash(),
            _ => 0,
        };
        let key = FmtKey { font, family, size_x100: (size * 100.0) as u32, weight };
        if let std::collections::hash_map::Entry::Vacant(e) = self.formats.entry(key) {
            let fmt = unsafe { Self::create_format(gfx, font, size, weight) }?;
            e.insert(fmt);
        }
        self.formats.get(&key)
    }

    unsafe fn create_format(gfx: &Gfx, font: Font, size: f32, weight: u16) -> Option<Fmt> {
        {
            let hello;
            let family = match font {
                Font::Text => &gfx.fonts.text,
                Font::Display => &gfx.fonts.display,
                Font::Icons => &gfx.fonts.icons,
                Font::Mono => &gfx.fonts.mono,
                Font::Script => &gfx.fonts.script,
                Font::Hello => {
                    hello = HELLO_FONT.lock().map(|g| g.clone()).unwrap_or_default();
                    if hello.is_empty() {
                        &gfx.fonts.script
                    } else {
                        &hello
                    }
                }
                Font::Clock => {
                    hello = CLOCK_FONT.lock().map(|g| g.clone()).unwrap_or_default();
                    if hello.is_empty() {
                        &gfx.fonts.display
                    } else {
                        &hello
                    }
                }
            };
            let format = gfx
                .dwrite
                .CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    gfx.letters_for(family),
                    DWRITE_FONT_WEIGHT(weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    windows::core::w!("en-us"),
                )
                .ok()?;
            let ellipsis = gfx.dwrite.CreateEllipsisTrimmingSign(&format).ok();
            Some(Fmt { format, ellipsis })
        }
    }
}

static HELLO_FONT: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Choose the family `Font::Hello` text is drawn with.
pub fn set_hello_font(name: &str) {
    let w = wide(name);
    if let Ok(mut g) = HELLO_FONT.lock() {
        if *g != w {
            *g = w;
        }
    }
}

static CLOCK_FONT: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Choose the family `Font::Clock` text is drawn with (empty: the display font).
pub fn set_clock_font(name: &str) {
    let w = wide(name);
    if let Ok(mut g) = CLOCK_FONT.lock() {
        if *g != w {
            *g = w;
        }
    }
}

fn clock_font_hash() -> u64 {
    CLOCK_FONT.lock().map(|g| g.iter().fold(11u64, |h, c| h.wrapping_mul(31).wrapping_add(*c as u64))).unwrap_or(0)
}

fn hello_font_hash() -> u64 {
    HELLO_FONT.lock().map(|g| g.iter().fold(7u64, |h, c| h.wrapping_mul(31).wrapping_add(*c as u64))).unwrap_or(0)
}

thread_local! {
    static FAMILIES: std::cell::RefCell<HashMap<String, bool>> = std::cell::RefCell::new(HashMap::new());
}

impl Gfx {
    /// Where a family is found: among the app's own letters, or (None) among Windows' fonts.
    pub fn letters_for(&self, family: &[u16]) -> Option<&IDWriteFontCollection> {
        self.letters
            .as_ref()
            .filter(|_| family == self.fonts.text.as_slice() || family == self.fonts.display.as_slice())
    }

    /// Whether a font family with this name is installed (remembered per name).
    pub fn font_installed(&self, name: &str) -> bool {
        if let Some(v) = FAMILIES.with(|m| m.borrow().get(name).copied()) {
            return v;
        }
        let found = unsafe {
            let mut coll = None;
            let mut idx = 0u32;
            let mut found = BOOL(0);
            let w = wide(name);
            self.dwrite.GetSystemFontCollection(&mut coll, false).is_ok()
                && coll.is_some_and(|c| {
                    c.FindFamilyName(PCWSTR(w.as_ptr()), &mut idx, &mut found).is_ok() && found.as_bool()
                })
        };
        FAMILIES.with(|m| m.borrow_mut().insert(name.to_string(), found));
        found
    }
}

pub fn d2c(c: Color) -> D2D1_COLOR_F {
    let c = if grey_flip() { flip_grey(c) } else { inked(c) };
    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
}

thread_local! {
    /// p565: greys turned round while a window in light mode draws (see `set_grey_flip`).
    static GREY_FLIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p565: while on, every grey drawn on this thread is turned round (white words turn black, a dark fill light), so a
/// window drawn for dark mode shows in light mode; colours, pictures and soft shadows stay as they are.
pub fn set_grey_flip(on: bool) {
    GREY_FLIP.with(|c| c.set(on));
}

/// p565: whether greys are turned round now.
pub fn grey_flip() -> bool {
    GREY_FLIP.with(|c| c.get())
}

/// p590: a grey as it shows now (turned round while a window draws light), for drawing done with the turning off.
pub fn flipped(c: Color) -> Color {
    if grey_flip() {
        flip_grey(c)
    } else {
        c
    }
}

thread_local! {
    /// p609: how dark the words are on the glass being drawn (0 white words, as over a dark screen; 1 dark ones).
    static INK: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// p609: Apple's glass stays light over something light, and what is on it turns dark: `k` of the way there from now on, for
/// every colour drawn on this thread (greys only: colours and pictures stay as they are). Every picture begins with 0.
pub fn set_ink(k: f32) {
    INK.with(|c| c.set(if k.is_finite() { k.clamp(0.0, 1.0) } else { 0.0 }));
}

/// p609: how dark the words are now (see `set_ink`).
pub fn ink() -> f32 {
    INK.with(|c| c.get())
}

/// p609: draws with every colour as it is given (the light on glass, an app's icon).
pub fn raw<T>(f: impl FnOnce() -> T) -> T {
    let k = INK.with(|c| c.replace(0.0));
    let out = f();
    INK.with(|c| c.set(k));
    out
}

/// p609: this colour is drawn as it is, however light the screen is behind the glass (a white word on a blue button). Only
/// for a colour handed straight to the painter.
pub fn keep(c: Color) -> Color {
    if ink() > 0.0 {
        Color::rgba(c.r + KEPT, c.g, c.b, c.a)
    } else {
        c
    }
}
const KEPT: f32 = 4.0;

/// p609: the colour itself, and whether it was to stay as it is (see `keep`).
fn kept(c: Color) -> (Color, bool) {
    if c.r >= KEPT {
        (Color::rgba(c.r - KEPT, c.g, c.b, c.a), true)
    } else {
        (c, false)
    }
}

/// p609: one colour over something dark, another over something light.
pub fn either(dark: Color, light: Color) -> Color {
    keep(dark.lerp(light, ink()))
}

/// p609: a colour as it shows now, for pictures worked out pixel by pixel.
pub fn inked(c: Color) -> Color {
    let (c, stays) = kept(c);
    if stays {
        return c;
    }
    let k = ink();
    if k <= 0.0 {
        return c;
    }
    let (hi, lo) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
    if hi - lo > 0.08 {
        return c;
    }
    let f = |v: f32| ((1.0 - v) / (1.0 - DARK_BASE)).clamp(0.0, 1.0);
    let to = if hi < 0.15 {
        // (a soft shade: over light glass hardly any of it, or it would be a grey patch there; solid black, as the words on a
        // white button, turns white with its button)
        let t = ((c.a - 0.45) / 0.30).clamp(0.0, 1.0);
        c.alpha(0.30).lerp(Color::rgba(f(c.r), f(c.g), f(c.b), c.a), t * t * (3.0 - 2.0 * t))
    } else {
        // (dark words on something light need a little more of themselves than white ones on something dark)
        Color::rgba(f(c.r), f(c.g), f(c.b), c.a * (1.0 + 0.5 * (1.0 - c.a).max(0.0)))
    };
    c.lerp(to, k)
}

/// p565: the dark grey of a window drawn for dark mode (`DARK_BASE` in each channel), which turns into pure white.
pub const DARK_BASE: f32 = 0.118;

/// A grey turned round (white for the dark window grey, black for white); a colour, or a soft dark shadow, as it is.
fn flip_grey(c: Color) -> Color {
    let (hi, lo) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
    // (a fully clear grey is the end of a fade, turned round with the rest of it)
    if hi - lo > 0.08 || (hi < 0.15 && c.a >= 0.001 && c.a < 0.45) {
        return c;
    }
    let f = |v: f32| ((1.0 - v) / (1.0 - DARK_BASE)).clamp(0.0, 1.0);
    Color::rgba(f(c.r), f(c.g), f(c.b), c.a)
}

/// p565: a clip in force (the drawing's transform when it was made), so a lens can lift them all for a moment and put
/// them back (see `Painter::lens_under`).
#[derive(Clone)]
enum ClipRec {
    Rect(D2D_RECT_F, Matrix3x2),
    Layer(ID2D1Geometry, D2D_RECT_F, Matrix3x2),
    /// The box, how far in from its two ends it fades out (see `Painter::push_fade_clip`), and whether those ends are its
    /// sides (else its top and its bottom).
    Fade(Rect, f32, f32, bool, Matrix3x2),
}

fn rf(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

// ---------------------------------------------------------------------------
// Painter
// ---------------------------------------------------------------------------

pub struct TextLayout {
    pub layout: IDWriteTextLayout,
    pub width: f32,
    pub height: f32,
    /// p614: one line longer than its box: where it fades out.
    pub fade: Option<EndFade>,
}

/// p614: the end of a line of text that does not fit: as it is up to `from`, gone at `to` (from the text's left).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct EndFade {
    pub from: f32,
    pub to: f32,
    /// It has pictures in it (emoji), which a brush cannot fade.
    pub pictures: bool,
}

/// p614: how a line `need` wide in type `size` big fades out at the end of a box `room` wide (None: it fits). Only a little
/// too long, only its last letter or so fades; much too long, about the last two.
fn end_fade(need: f32, room: f32, size: f32, pictures: bool) -> Option<EndFade> {
    let over = need - room;
    // (a box measured for its words is now and then a hair narrower than they are)
    if over <= 0.75 || room < 1.0 {
        return None;
    }
    let long = (over + 0.5 * size).min(1.8 * size).min(room * 0.6);
    Some(EndFade { from: room - long, to: room, pictures })
}

/// p614: words written from right to left end at the left: they keep the three dots.
fn right_to_left(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

/// p614: has emoji or other small pictures among its letters.
fn has_pictures(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x2300..=0x2BFF | 0xFE0F | 0x1F000..=0x1FFFF))
}

/// p614: how far a list or a chat fades out at the edges of its view, with `before` and `after` hidden past them: as much as
/// is hidden, up to a line or so, so nothing changes at once as it starts to scroll, and at its ends nothing is faded.
fn scroll_fades(room: f32, before: f32, after: f32) -> (f32, f32) {
    let most = 22.0f32.min(room * 0.3).max(0.0);
    (before.clamp(0.0, most), after.clamp(0.0, most))
}

impl TextLayout {
    /// Caret slot right after UTF-16 index `pos - 1` (the end of the text
    /// when `pos` is its length): (x, line top, line height), layout-relative.
    pub fn caret(&self, pos: u32) -> (f32, f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = self.layout.HitTestTextPosition(pos.saturating_sub(1), pos > 0, &mut x, &mut y, &mut m);
        }
        (x, m.top, m.height)
    }
}

#[allow(dead_code)]
/// p567: a section drawn aside (see `Painter::begin_soft`), to be drawn out of focus.
pub struct Soft {
    prev: ID2D1Image,
    list: ID2D1CommandList,
}

pub struct Painter<'a> {
    pub dc: ID2D1DeviceContext,
    pub gfx: &'a Gfx,
    res: &'a mut Res,
    /// Global opacity multiplier for everything drawn.
    pub alpha: f32,
    /// Device scale (pixels per logical unit) — used for pixel snapping.
    pub scale: f32,
    base: Matrix3x2,
    local: Matrix3x2,
    dc1: Option<ID2D1DeviceContext1>,
    /// Rounded shapes get smooth corners (Apple's continuous corners: the curve starts earlier along the edge and
    /// eases into the corner, instead of a round arc that starts all at once). Off unless a window turns it on.
    pub smooth: bool,
    /// p592: how much smoothing those corners get (1 = full, as before; 0 = a plain round corner). A window can draw
    /// with less (Siri's panel and window: half).
    pub smoothing: f32,
    /// How dark the soft shade behind small light words is (0: none). For words that lie straight on clear glass.
    pub shade: f32,
    /// p616: a thin soft edge just under white words (0 none - 1): for words that stay white over something light too.
    pub drop: f32,
    /// p634: how many of the window's units are one of Apple's points (1.2417 in the Control Center and the menu bar's
    /// panels): letters are spaced by their size in points (`spacing`).
    pub unit: f32,
    /// p565: the clips in force, oldest first.
    clips: std::cell::RefCell<Vec<ClipRec>>,
}

thread_local! {
    /// Where the pointer is, in the coordinates of the window drawing now (it says so as it starts drawing).
    static POINTER: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) };
}

/// The window drawing now says where the pointer is (its own coordinates), or None. Said after `Host::begin_draw`, which
/// forgets what the window drawn before said.
pub fn set_pointer(p: Option<(f32, f32)>) {
    POINTER.with(|c| c.set(p));
}

/// Where the pointer is for the window drawing now.
pub fn pointer() -> Option<(f32, f32)> {
    POINTER.with(|c| c.get())
}

impl<'a> Painter<'a> {
    pub fn new(dc: ID2D1DeviceContext, gfx: &'a Gfx, res: &'a mut Res, scale: f32, ox: f32, oy: f32) -> Self {
        let base = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: ox, M32: oy };
        unsafe {
            dc.SetTransform(&base);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(i) = &gfx.ink {
                dc.SetTextRenderingParams(i);
            }
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let dc1 = dc.cast::<ID2D1DeviceContext1>().ok();
        Self {
            dc,
            gfx,
            res,
            alpha: 1.0,
            scale,
            base,
            local: Matrix3x2::identity(),
            dc1,
            // p593: every painter draws smooth corners, at the smoothing measured from the user's icon
            smooth: true,
            smoothing: SMOOTHING,
            shade: 0.0,
            drop: 0.0,
            unit: 1.0,
            clips: std::cell::RefCell::new(Vec::new()),
        }
    }

    #[allow(dead_code)]
    pub fn frame_number(&self) -> u64 {
        self.res.frame
    }

    pub fn clear(&self) {
        unsafe { self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 })) }
    }

    /// Set an extra local transform: uniform scale `s` around (cx, cy) then translate (dx, dy).
    pub fn set_local(&mut self, s: f32, cx: f32, cy: f32, dx: f32, dy: f32) {
        self.local = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: cx - s * cx + dx, M32: cy - s * cy + dy };
        let m = self.local * self.base;
        unsafe { self.dc.SetTransform(&m) }
    }

    /// Scale everything drawn next by `s` about (`cx`, `cy`). Returns the previous transform for
    /// `pop_local`; it stacks on top of any transform set with `set_local`.
    pub fn push_scale(&mut self, s: f32, cx: f32, cy: f32) -> Matrix3x2 {
        let prev = self.local;
        let s = s.max(0.001);
        let m = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: cx - s * cx, M32: cy - s * cy };
        self.local = m * prev;
        let t = self.local * self.base;
        unsafe { self.dc.SetTransform(&t) }
        prev
    }

    /// p567: move everything drawn next by (`dx`, `dy`). Returns the previous transform for `pop_local`; it stacks on
    /// top of any transform set with `set_local`.
    pub fn push_move(&mut self, dx: f32, dy: f32) -> Matrix3x2 {
        let prev = self.local;
        let m = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: dx, M32: dy };
        self.local = m * prev;
        let t = self.local * self.base;
        unsafe { self.dc.SetTransform(&t) }
        prev
    }

    /// p567: where `r` (in the units drawn in now) lands in the window's own units (the local transforms applied).
    pub fn placed(&self, r: Rect) -> Rect {
        let m = self.local;
        let (x0, y0) = (r.x * m.M11 + r.y * m.M21 + m.M31, r.x * m.M12 + r.y * m.M22 + m.M32);
        let (x1, y1) = (r.right() * m.M11 + r.bottom() * m.M21 + m.M31, r.right() * m.M12 + r.bottom() * m.M22 + m.M32);
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }

    /// Squash everything drawn next vertically around the line `py` (a flap
    /// folding). Returns the previous transform for `pop_local`; it stacks on
    /// top of any transform set with `set_local`.
    pub fn push_scale_y(&mut self, sy: f32, py: f32) -> Matrix3x2 {
        let prev = self.local;
        let sy = sy.max(0.001);
        let m = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: sy, M31: 0.0, M32: py - sy * py };
        self.local = m * prev;
        let t = self.local * self.base;
        unsafe { self.dc.SetTransform(&t) }
        prev
    }

    /// Turn everything drawn next by `deg` degrees (clockwise) about (`cx`, `cy`). Returns the previous transform for
    /// `pop_local`; it stacks on top of any transform set with `set_local`.
    pub fn push_rotate(&mut self, deg: f32, cx: f32, cy: f32) -> Matrix3x2 {
        let prev = self.local;
        let (s, c) = deg.to_radians().sin_cos();
        let m = Matrix3x2 { M11: c, M12: s, M21: -s, M22: c, M31: cx - c * cx + s * cy, M32: cy - s * cx - c * cy };
        self.local = m * prev;
        let t = self.local * self.base;
        unsafe { self.dc.SetTransform(&t) }
        prev
    }

    pub fn pop_local(&mut self, prev: Matrix3x2) {
        self.local = prev;
        let t = prev * self.base;
        unsafe { self.dc.SetTransform(&t) }
    }

    pub fn reset_local(&mut self) {
        self.local = Matrix3x2::identity();
        unsafe { self.dc.SetTransform(&self.base) }
    }

    fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.res.brush.SetColor(&d2c(c.alpha(self.alpha))) };
        &self.res.brush
    }

    pub fn push_clip(&self, r: Rect) {
        unsafe { self.dc.PushAxisAlignedClip(&rf(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
        self.clips.borrow_mut().push(ClipRec::Rect(rf(r), self.now_transform()));
    }

    /// (p614: the end of `push_scroll_clip` and `push_row_clip` too)
    pub fn pop_clip(&self) {
        let last = self.clips.borrow_mut().pop();
        unsafe {
            match last {
                Some(ClipRec::Layer(..) | ClipRec::Fade(..)) => self.dc.PopLayer(),
                _ => self.dc.PopAxisAlignedClip(),
            }
        }
    }

    /// p565: the drawing's transform now.
    fn now_transform(&self) -> Matrix3x2 {
        let mut t = Matrix3x2::identity();
        unsafe { self.dc.GetTransform(&mut t) };
        t
    }

    /// Like `push_clip`, but with round corners (Apple's smooth ones): what is drawn until `pop_round_clip` stays
    /// inside them. False (nothing clipped, do not pop) when it cannot be made.
    pub fn push_round_clip(&self, r: Rect, radius: f32) -> bool {
        let Some(g) = self.path(|b| b.smooth_rounded_rect(r, radius)) else {
            return false;
        };
        self.push_layer(&g, rf(r));
        self.clips.borrow_mut().push(ClipRec::Layer(g, rf(r), self.now_transform()));
        true
    }

    /// p565: a layer drawn only inside `g` (made in the drawing's transform now).
    fn push_layer(&self, g: &ID2D1Geometry, bounds: D2D_RECT_F) {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: bounds,
            geometricMask: ManuallyDrop::new(Some(g.clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe { self.dc.PushLayer(&params, None::<&ID2D1Layer>) };
        let _ = ManuallyDrop::into_inner(params.geometricMask);
    }

    /// p553: draw only inside a geometry (any shape, holes too) until `pop_round_clip`.
    pub fn push_geo_clip(&self, g: &ID2D1Geometry, bounds: Rect) {
        self.push_layer(g, rf(bounds));
        self.clips.borrow_mut().push(ClipRec::Layer(g.clone(), rf(bounds), self.now_transform()));
    }

    /// Draw only inside `r`, softly: what is drawn until `pop_round_clip` fades out over the first `top` and the last
    /// `bot` of it (0: a plain edge), as content fades where it runs under a bar. False (nothing clipped, do not pop)
    /// when it cannot be made.
    pub fn push_fade_clip(&self, r: Rect, top: f32, bot: f32) -> bool {
        self.push_fade(r, top, bot, false)
    }

    fn push_fade(&self, r: Rect, first: f32, last: f32, sideways: bool) -> bool {
        if !self.fade_layer(r, first, last, sideways) {
            return false;
        }
        self.clips.borrow_mut().push(ClipRec::Fade(r, first, last, sideways, self.now_transform()));
        true
    }

    /// p614: the view of a list or a chat that scrolls: what is drawn until `pop_clip` stays inside `r` and fades out at
    /// its top and its bottom where more of it is hidden (`above`, `below`: how much).
    pub fn push_scroll_clip(&self, r: Rect, above: f32, below: f32) {
        let (a, b) = scroll_fades(r.h, above, below);
        if (a <= 0.5 && b <= 0.5) || !self.push_fade(r, a, b, false) {
            self.push_clip(r);
        }
    }

    /// p614: the same for a row that scrolls sideways.
    pub fn push_row_clip(&self, r: Rect, before: f32, after: f32) {
        let (a, b) = scroll_fades(r.w, before, after);
        if (a <= 0.5 && b <= 0.5) || !self.push_fade(r, a, b, true) {
            self.push_clip(r);
        }
    }

    /// The layer of `push_fade_clip` (made in the drawing's transform now).
    fn fade_layer(&self, r: Rect, top: f32, bot: f32, sideways: bool) -> bool {
        let long = if sideways { r.w } else { r.h };
        if long < 1.0 {
            return false;
        }
        let (a, b) = ((top / long).clamp(0.0, 0.5), 1.0 - (bot / long).clamp(0.0, 0.5));
        // (eased in and out, so neither end of a fade shows as a line)
        const EASE: [f32; 5] = [0.0, 0.156, 0.5, 0.844, 1.0];
        let mut stops = [D2D1_GRADIENT_STOP::default(); 10];
        for (i, v) in EASE.iter().enumerate() {
            let u = i as f32 / 4.0;
            let (vt, vb) = (if a > 0.0 { *v } else { 1.0 }, if b < 1.0 { *v } else { 1.0 });
            stops[i] = D2D1_GRADIENT_STOP { position: a * u, color: d2c(Color::black(vt)) };
            stops[9 - i] = D2D1_GRADIENT_STOP { position: 1.0 - (1.0 - b) * u, color: d2c(Color::black(vb)) };
        }
        let props = if sideways {
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(r.x, 0.0), endPoint: v2(r.right(), 0.0) }
        } else {
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(0.0, r.y), endPoint: v2(0.0, r.bottom()) }
        };
        let Some(brush) = self.stops_brush(&props, &stops) else { return false };
        self.push_brush_layer(brush, r);
        true
    }

    fn stops_brush(
        &self,
        props: &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
        stops: &[D2D1_GRADIENT_STOP],
    ) -> Option<ID2D1LinearGradientBrush> {
        unsafe {
            let coll = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
            .ok()?;
            self.dc.CreateLinearGradientBrush(props, None, &coll).ok()
        }
    }

    /// p614: a brush of `c` up to `from`, gone at `to` (x, eased, so neither end of it shows as a line).
    fn end_brush(&self, from: f32, to: f32, c: Color) -> Option<ID2D1LinearGradientBrush> {
        let stop = |position: f32, k: f32| D2D1_GRADIENT_STOP { position, color: d2c(c.alpha(k)) };
        let stops = [stop(0.0, 1.0), stop(0.25, 0.844), stop(0.5, 0.5), stop(0.75, 0.156), stop(1.0, 0.0)];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(from, 0.0), endPoint: v2(to, 0.0) };
        self.stops_brush(&props, &stops)
    }

    /// A layer inside `r`, as see-through as `brush` is.
    fn push_brush_layer(&self, brush: ID2D1LinearGradientBrush, r: Rect) {
        unsafe {
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rf(r),
                geometricMask: ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(Some(brush.into())),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None::<&ID2D1Layer>);
            let _ = ManuallyDrop::into_inner(params.opacityBrush);
        }
    }

    pub fn pop_round_clip(&self) {
        unsafe { self.dc.PopLayer() }
        self.clips.borrow_mut().pop();
    }

    pub fn fill_rect(&self, r: Rect, c: Color) {
        if c.a * self.alpha <= 0.001 {
            return;
        }
        unsafe { self.dc.FillRectangle(&rf(r), self.brush(c)) }
    }

    /// Rounded rect drawn straight on the context, with no cached geometry. For shapes whose size
    /// changes every frame (a growing bar, a shimmer), where caching one entry per size would only
    /// churn memory.
    pub fn fill_rounded_live(&self, r: Rect, radius: f32, c: Color) {
        if c.a * self.alpha <= 0.001 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        // p593: smooth corners; a capsule (round ends) is the same either way, so it stays the quick round fill
        // (p627: a small one: on one 40 px tall the two are a quarter of a pixel apart, see `pill_edge`)
        let pill = rad * self.scale > 20.0 && (r.w - r.h).abs() > 0.5;
        if (rad < r.w.min(r.h) * 0.5 - 0.25 || pill) && rad > 0.25 {
            if let Some(g) = self.path(|b| b.smooth_rounded_rect(r, rad)) {
                unsafe { self.dc.FillGeometry(&g, self.brush(c), None) };
                return;
            }
        }
        let rr = D2D1_ROUNDED_RECT { rect: rf(r), radiusX: rad, radiusY: rad };
        unsafe { self.dc.FillRoundedRectangle(&rr, self.brush(c)) }
    }

    /// A polygon filled with a horizontal gradient running from `x0` to `x1`. `stops` are
    /// (position 0..1, color). For soft, gradient-shaded glows whose outline changes every frame.
    pub fn fill_gradient_poly(&self, pts: &[(f32, f32)], stops: &[(f32, Color)], x0: f32, x1: f32) {
        if pts.len() < 3 || stops.len() < 2 || x1 - x0 < 0.5 {
            return;
        }
        let Some(g) = self.path(|b| {
            b.move_to(pts[0].0, pts[0].1);
            for p in &pts[1..] {
                b.line_to(p.0, p.1);
            }
        }) else {
            return;
        };
        let mut buf = [D2D1_GRADIENT_STOP::default(); 8];
        let n = stops.len().min(buf.len());
        for (slot, (pos, c)) in buf.iter_mut().zip(stops) {
            *slot = D2D1_GRADIENT_STOP { position: *pos, color: d2c(c.alpha(self.alpha)) };
        }
        let stops = &buf[..n];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(x0, 0.0), endPoint: v2(x1, 0.0) };
        unsafe {
            let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(brush) = self.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            self.dc.FillGeometry(&g, &brush, None);
        }
    }

    /// p625: the light under the pointer, or where something is pressed: `k` strong at (`cx`, `cy`), softer the further from there and gone
    /// `spread` away. All of it is added to the glass and nothing painted over it (`shine_pixels`), so it glows in the glass's own colour
    /// as Apple's does (it was a flat white spot). `edge`: how strong the glass's edge catches it as well: a line one pixel wide just
    /// inside the edge and a soft glow behind that, brightest where the light is nearest, so it runs along the edge as the light moves.
    pub fn glow_rounded(&self, r: Rect, radius: f32, cx: f32, cy: f32, spread: f32, k: f32, edge: f32) {
        let (k, edge) = (k * self.alpha, edge * self.alpha);
        if k.max(edge) <= 0.002 || spread < 0.5 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let mut kept = self.res.shine.borrow_mut();
        if kept.is_none() {
            *kept = self.res.rim_pic(0, 0, SHINE, SHINE, 1, &shine_pixels(), 1.0).and_then(|pic| {
                let props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
                };
                let brush = unsafe { self.dc.CreateBitmapBrush(&pic.bmp, Some(&props), None).ok()? };
                Some((brush, pic))
            });
        }
        let Some((brush, _)) = kept.as_ref() else { return };
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        let shape = |r: Rect, rad: f32| {
            let smooth = self.smooth;
            self.path(|b| if smooth { b.smooth_rounded_rect(r, rad) } else { b.rounded_rect(r, rad, true) })
        };
        let lay = |reach: f32, a: f32| unsafe {
            let m = 2.0 * reach / SHINE as f32;
            brush.SetTransform(&Matrix3x2 { M11: m, M12: 0.0, M21: 0.0, M22: m, M31: cx - reach, M32: cy - reach });
            brush.SetOpacity(a.min(1.0));
        };
        if k > 0.002 {
            // (p593: it fills the same smooth outline as the shape it lights)
            if let Some(g) = shape(r, rad) {
                lay(spread, k);
                unsafe { self.dc.FillGeometry(&g, brush, None) };
            }
        }
        if edge > 0.002 && r.w.min(r.h) > 12.0 {
            let px = 1.0 / self.scale.max(0.5);
            // (the edge is where the rim's is: on whole pixels of the screen)
            let m = self.local * self.base;
            let snap = |v: f32, k: f32, o: f32| if k.abs() > 0.01 { ((v * k + o).round() - o) / k } else { v };
            let (x0, y0) = (snap(r.x, m.M11, m.M31), snap(r.y, m.M22, m.M32));
            let (x1, y1) = (snap(r.right(), m.M11, m.M31), snap(r.bottom(), m.M22, m.M32));
            let r = Rect::new(x0, y0, x1 - x0, y1 - y0);
            // (each ring lies wholly inside the edge: its outer side is the edge itself, its inner side the same shape, smaller. The
            // wide ones are so faint that no step shows between them)
            for (wide, a) in
                [(px, 1.0), (px + 1.0, 0.07), (px + 2.2, 0.06), (px + 3.8, 0.05), (px + 5.8, 0.04), (px + 8.2, 0.03)]
            {
                let (inner, irad) = (r.inset(wide), (rad - wide).max(0.0));
                if inner.w <= 1.0 || inner.h <= 1.0 {
                    break;
                }
                let smooth = self.smooth;
                let ring = self.path(|b| {
                    b.holes();
                    for (r, rad) in [(r, rad), (inner, irad)] {
                        if smooth {
                            b.smooth_rounded_rect(r, rad);
                        } else {
                            b.rounded_rect(r, rad, true);
                        }
                    }
                });
                if let Some(g) = ring {
                    lay(spread, edge * a);
                    unsafe { self.dc.FillGeometry(&g, brush, None) };
                }
            }
        }
    }

    /// A shape filled with a vertical gradient from `y0` to `y1`; `stops` are (position 0..1, color).
    pub fn fill_geometry_vgrad(&self, g: &ID2D1Geometry, y0: f32, y1: f32, stops: &[(f32, Color)]) {
        if stops.len() < 2 || y1 - y0 < 0.5 {
            return;
        }
        let mut buf = [D2D1_GRADIENT_STOP::default(); 24];
        let n = stops.len().min(buf.len());
        for (slot, (pos, c)) in buf.iter_mut().zip(stops) {
            *slot = D2D1_GRADIENT_STOP { position: *pos, color: d2c(c.alpha(self.alpha)) };
        }
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(0.0, y0), endPoint: v2(0.0, y1) };
        unsafe {
            let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                &buf[..n],
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(brush) = self.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            self.dc.FillGeometry(g, &brush, None);
        }
    }

    /// A shape filled with a horizontal gradient from `x0` to `x1`; `stops` are (position 0..1, color).
    pub fn fill_geometry_hgrad(&self, g: &ID2D1Geometry, x0: f32, x1: f32, stops: &[(f32, Color)]) {
        if stops.len() < 2 || x1 - x0 < 0.5 {
            return;
        }
        let mut buf = [D2D1_GRADIENT_STOP::default(); 8];
        let n = stops.len().min(buf.len());
        for (slot, (pos, c)) in buf.iter_mut().zip(stops) {
            *slot = D2D1_GRADIENT_STOP { position: *pos, color: d2c(c.alpha(self.alpha)) };
        }
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(x0, 0.0), endPoint: v2(x1, 0.0) };
        unsafe {
            let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                &buf[..n],
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(brush) = self.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            self.dc.FillGeometry(g, &brush, None);
        }
    }

    /// p569: the picture of nothing playing (or of a song with no cover): a plain light squircle, no note, a
    /// little lighter at the top.
    pub fn light_squircle(&self, r: Rect, radius: f32) {
        if r.w < 1.0 || r.h < 1.0 {
            return;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        match self.path(|b| b.smooth_rounded_rect(r, rad)) {
            Some(g) => self.fill_geometry_vgrad(
                &g,
                r.y,
                r.bottom(),
                &[(0.0, Color::rgba(0.86, 0.86, 0.89, 0.42)), (1.0, Color::rgba(0.80, 0.80, 0.84, 0.32))],
            ),
            None => self.fill_rounded(r, rad, Color::rgba(0.84, 0.84, 0.87, 0.36)),
        }
    }

    /// p592: a kept shape's kind with its smoothing in it (full smoothing keeps the kind as it was), so shapes with
    /// less smoothing are kept apart from the others.
    fn smooth_kind(&self, base: u8) -> u8 {
        let s8 = (self.smoothing.clamp(0.0, 1.0) * 8.0).round() as u8;
        if s8 >= 8 {
            base
        } else {
            160 + s8 * 10 + (base - 10)
        }
    }

    pub fn fill_rounded(&self, r: Rect, radius: f32, c: Color) {
        if c.a * self.alpha <= 0.001 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        if rad <= 0.01 {
            self.fill_rect(r, c);
            return;
        }
        let key = (if self.smooth { self.smooth_kind(11) } else { 1 }, q(r.w), q(r.h), q(rad), 0);
        let smooth = self.smooth;
        // p593: the shape kept (its size to a quarter px) centred on the real box, so it lies on the glass and the rim
        // drawn there (it was pinned to the top left: the right and bottom edges up to half a device pixel off them)
        let (x, y) = (r.x + (r.w - uq(key.1)) * 0.5, r.y + (r.h - uq(key.2)) * 0.5);
        self.fill_cached(key, x, y, c, |b| {
            let local = Rect::new(0.0, 0.0, uq(key.1), uq(key.2));
            if smooth {
                b.smooth_rounded_rect(local, uq(key.3));
            } else {
                b.rounded_rect(local, uq(key.3), true)
            }
        });
    }

    /// p593: `r` moved to whole device pixels (when nothing turns or scales the drawing), so a picture drawn over it at
    /// its own size stays crisp.
    pub fn snap_px(&self, r: Rect) -> Rect {
        let m = self.local * self.base;
        if m.M12.abs() > 1e-6 || m.M21.abs() > 1e-6 || m.M11.abs() < 1e-3 || m.M22.abs() < 1e-3 {
            return r;
        }
        let sx = |v: f32| ((v * m.M11 + m.M31).round() - m.M31) / m.M11;
        let sy = |v: f32| ((v * m.M22 + m.M32).round() - m.M32) / m.M22;
        let (x0, y0) = (sx(r.x), sy(r.y));
        Rect::new(x0, y0, sx(r.right()) - x0, sy(r.bottom()) - y0)
    }

    /// The size of `r` in device pixels (whole).
    pub fn px_size(&self, r: Rect) -> (u32, u32) {
        let m = self.local * self.base;
        ((r.w * m.M11.abs()).round().max(1.0) as u32, (r.h * m.M22.abs()).round().max(1.0) as u32)
    }

    /// Fill a shape that is built at the origin and drawn at (x, y).
    ///
    /// The tessellation is cached on the GPU as an ID2D1GeometryRealization
    /// keyed by `key`. Re-tessellating and streaming every rounded shape each
    /// frame makes some drivers (e.g. on ARM laptops) grow their dynamic
    /// upload heap by ~64 MB; realized geometry is uploaded once.
    pub fn fill_cached(&self, key: RKey, x: f32, y: f32, c: Color, build: impl FnOnce(&PathBuilder)) {
        if c.a * self.alpha <= 0.001 {
            return;
        }
        self.fill_cached_with(key, x, y, self.brush(c), build);
    }

    /// p593: which smoothing a cached shape was built with (part of its key).
    fn smooth_tag(&self) -> u8 {
        (self.smoothing.clamp(0.0, 1.0) * 20.0).round() as u8
    }

    /// `fill_cached` with any brush (a picture, a gradient). The shape is drawn moved to (`x`, `y`), so a brush that
    /// is laid out in the painter's own space is moved back by the same amount first.
    fn fill_cached_with(&self, key: RKey, x: f32, y: f32, brush: &ID2D1Brush, build: impl FnOnce(&PathBuilder)) {
        let at = Matrix3x2::translation(x, y) * self.local * self.base;
        let restore = self.local * self.base;
        let Some(dc1) = &self.dc1 else {
            // pre-8.1 fallback: plain path fill
            if let Some(g) = self.path(build) {
                unsafe {
                    self.dc.SetTransform(&at);
                    self.dc.FillGeometry(&g, brush, None);
                    self.dc.SetTransform(&restore);
                }
            }
            return;
        };
        let frame = self.res.frame;
        let tag = self.smooth_tag();
        let mut cache = self.res.realizations.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(e) = cache.entry((key, tag)) {
            let Some(g) = self.path(build) else { return };
            let tol = D2D1_DEFAULT_FLATTENING_TOLERANCE / self.scale.max(1.0);
            let Ok(real) = (unsafe { dc1.CreateFilledGeometryRealization(&g, tol) }) else { return };
            e.insert((real, frame));
        }
        let entry = cache.get_mut(&(key, tag)).unwrap();
        entry.1 = frame;
        unsafe {
            self.dc.SetTransform(&at);
            dc1.DrawGeometryRealization(&entry.0, brush);
            self.dc.SetTransform(&restore);
        }
    }

    // Outlines, lines and arcs are built as *filled* paths on purpose: on
    // some GPU drivers Direct2D's stroke pipeline allocates ~65 MB of scratch
    // memory on first use, while fills stay at a few MB.

    /// Rounded-rect outline of `width`, centered on the edge of `r`.
    pub fn stroke_rounded(&self, r: Rect, radius: f32, width: f32, c: Color) {
        if c.a * self.alpha <= 0.001 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        let key = (if self.smooth { self.smooth_kind(12) } else { 2 }, q(r.w), q(r.h), q(rad), q(width));
        let smooth = self.smooth;
        // (p593: centred on the real box, as `fill_rounded`)
        let (x, y) = (r.x + (r.w - uq(key.1)) * 0.5, r.y + (r.h - uq(key.2)) * 0.5);
        self.fill_cached(key, x, y, c, |b| {
            let (w, ht, rad, h) = (uq(key.1), uq(key.2), uq(key.3), uq(key.4) * 0.5);
            let local = Rect::new(0.0, 0.0, w, ht);
            let inner = local.inset(h);
            if smooth {
                // the ring between two smooth outlines (filled with the alternate rule, so the inside stays clear)
                b.smooth_rounded_rect(local.expand(h), rad + h);
                if inner.w > 0.0 && inner.h > 0.0 {
                    b.smooth_rounded_rect_ccw(inner, (rad - h).max(0.0));
                }
            } else {
                b.rounded_rect(local.expand(h), rad + h, true);
                if inner.w > 0.0 && inner.h > 0.0 {
                    b.rounded_rect(inner, (rad - h).max(0.0), false);
                }
            }
        });
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        if c.a * self.alpha <= 0.001 {
            return;
        }
        let key = (5, q(radius), 0, 0, 0);
        self.fill_cached(key, cx, cy, c, |b| b.circle(0.0, 0.0, uq(key.1), true));
    }

    /// `arc` for arcs that are drawn every frame (a badge's corner highlights): the outline is built
    /// once per size and angle (angles to 1/256 rad) and later frames only move and tint it.
    #[allow(clippy::too_many_arguments)]
    pub fn arc_cached(&self, cx: f32, cy: f32, radius: f32, start: f32, sweep: f32, width: f32, c: Color) {
        if sweep.abs() < 0.001 || c.a * self.alpha <= 0.001 {
            return;
        }
        if sweep.abs() >= std::f32::consts::TAU - 0.001 {
            self.stroke_circle(cx, cy, radius, width, c);
            return;
        }
        let (start, sweep) = if sweep < 0.0 { (start + sweep, -sweep) } else { (start, sweep) };
        let ang = |v: f32| (v * 256.0).round() as i32;
        let key = (31, q(radius), ang(start), ang(sweep), q(width));
        self.fill_cached(key, cx, cy, c, |b| {
            b.arc_stroke(0.0, 0.0, uq(key.1), key.2 as f32 / 256.0, key.3 as f32 / 256.0, uq(key.4))
        });
    }

    /// A dashed outline in the style of a drop zone: short straight dashes along a rounded rectangle.
    /// Built once per size (all dashes in one cached shape), so a frame costs a single draw.
    pub fn dashed_rounded(&self, r: Rect, radius: f32, width: f32, c: Color) {
        if c.a * self.alpha <= 0.001 || r.w <= 8.0 || r.h <= 8.0 {
            return;
        }
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        // (p593: round smooth corners when the painter draws them; the smoothing is in the kept shape's tag)
        let sm = if self.smooth { self.smoothing } else { 0.0 };
        let key = (if self.smooth { 33 } else { 32 }, q(r.w), q(r.h), q(rad), q(width));
        let (x, y) = (r.x + (r.w - uq(key.1)) * 0.5, r.y + (r.h - uq(key.2)) * 0.5);
        self.fill_cached(key, x, y, c, |b| {
            for d in dash_quads(uq(key.1), uq(key.2), uq(key.3), sm, 7.0, 6.0, uq(key.4) * 0.5) {
                b.move_to(d[0].0, d[0].1);
                b.line_to(d[1].0, d[1].1);
                b.line_to(d[2].0, d[2].1);
                b.line_to(d[3].0, d[3].1);
                b.close();
            }
        });
    }

    /// Ring of `width` centered on a circle of `radius`.
    pub fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, c: Color) {
        if c.a * self.alpha <= 0.001 {
            return;
        }
        let key = (3, q(radius), q(width), 0, 0);
        self.fill_cached(key, cx, cy, c, |b| {
            let (r, h) = (uq(key.1), uq(key.2) * 0.5);
            b.circle(0.0, 0.0, r + h, true);
            if r > h {
                b.circle(0.0, 0.0, r - h, false);
            }
        });
    }

    /// Line with round caps (a filled capsule).
    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        if c.a * self.alpha <= 0.001 {
            return;
        }
        let h = width * 0.5;
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.01 {
            self.fill_circle(x0, y0, h, c);
            return;
        }
        let key = (4, q(dx), q(dy), q(width), 0);
        self.fill_cached(key, x0, y0, c, |b| {
            let (dx, dy, h) = (uq(key.1), uq(key.2), uq(key.3) * 0.5);
            let len = (dx * dx + dy * dy).sqrt().max(0.001);
            let (nx, ny) = (-dy / len * h, dx / len * h);
            b.move_to(nx, ny);
            b.line_to(dx + nx, dy + ny);
            b.arc_to(dx - nx, dy - ny, h, false);
            b.line_to(-nx, -ny);
            b.arc_to(nx, ny, h, false);
            b.close();
        });
    }

    pub fn fill_geometry(&self, g: &ID2D1Geometry, c: Color) {
        unsafe { self.dc.FillGeometry(g, self.brush(c), None) }
    }

    /// Circular arc with round caps from `start` (radians, 0 = 12 o'clock,
    /// clockwise) spanning `sweep`.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&self, cx: f32, cy: f32, radius: f32, start: f32, sweep: f32, width: f32, c: Color) {
        if sweep.abs() < 0.001 || c.a * self.alpha <= 0.001 {
            return;
        }
        if sweep.abs() >= std::f32::consts::TAU - 0.001 {
            self.stroke_circle(cx, cy, radius, width, c);
            return;
        }
        let (start, sweep) = if sweep < 0.0 { (start + sweep, -sweep) } else { (start, sweep) };
        if let Some(g) = self.path(|b| b.arc_stroke(cx, cy, radius, start, sweep, width)) {
            self.fill_geometry(&g, c);
        }
    }

    /// Path builder using the shared factory.
    pub fn path(&self, build: impl FnOnce(&PathBuilder)) -> Option<ID2D1Geometry> {
        unsafe {
            let path = self.gfx.d2d_factory.CreatePathGeometry().ok()?;
            let sink = path.Open().ok()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            let b = PathBuilder {
                sink: sink.clone(),
                open: std::cell::Cell::new(false),
                smoothing: self.smoothing.clamp(0.0, 1.0),
                at: std::cell::Cell::new((0.0, 0.0)),
                from: std::cell::Cell::new((0.0, 0.0)),
            };
            build(&b);
            b.finish();
            sink.Close().ok()?;
            path.cast().ok()
        }
    }

    // -- text ---------------------------------------------------------------

    pub fn layout(&mut self, s: &str, style: &TextStyle, max_w: f32, max_h: f32) -> Option<TextLayout> {
        let gfx = self.gfx;
        if !(max_w.is_finite() && max_h.is_finite()) {
            return None;
        }
        // (p634: the app's own letters only: pictures, code and handwriting keep their own)
        let own = gfx.letters.is_some() && matches!(style.font, Font::Text | Font::Display);
        let space = if own { spacing(style.size / self.unit) * style.size } else { 0.0 };
        // the same text in the same box and font: reuse the finished layout
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            s.hash(&mut h);
            LKey {
                text: h.finish(),
                len: s.len() as u32,
                fmt: FmtKey {
                    font: style.font,
                    family: match style.font {
                        Font::Hello => hello_font_hash(),
                        Font::Clock => clock_font_hash(),
                        _ => 0,
                    },
                    size_x100: (style.size * 100.0) as u32,
                    weight: style.weight,
                },
                w: q(max_w.max(1.0)),
                h: q(max_h.max(1.0)),
                align: style.align as u8,
                valign: style.valign as u8,
                wrap: style.wrap,
                space: (space * 1000.0) as i32 * 1000 + (style.lead * 10.0) as i32,
            }
        };
        let frame = self.res.frame;
        if let Some(e) = self.res.layouts.get_mut(&key) {
            e.3 = frame;
            return Some(TextLayout { layout: e.0.clone(), width: e.1, height: e.2, fade: e.4 });
        }
        let fmt = self.res.format(gfx, style.font, style.size, style.weight)?;
        let (form, dots) = (fmt.format.clone(), fmt.ellipsis.clone());
        let text = utf16(s);
        unsafe {
            let layout = gfx.dwrite.CreateTextLayout(&text, &form, max_w.max(1.0), max_h.max(1.0)).ok()?;
            if style.lead > 0.0 {
                let (line, size) = (style.lead, style.size);
                let _ = layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, line * 0.5 + size * 0.37);
            }
            let _ = layout.SetTextAlignment(match style.align {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = layout.SetParagraphAlignment(match style.valign {
                Align::Start => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                Align::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                Align::End => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
            });
            if !style.wrap {
                let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            } else {
                let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            }
            if matches!(style.font, Font::Display | Font::Mono | Font::Clock) {
                if let Some(t) = &self.res.tnum {
                    let _ = layout.SetTypography(t, DWRITE_TEXT_RANGE { startPosition: 0, length: text.len() as u32 });
                }
            }
            if space.abs() > 0.005 {
                if let Ok(l) = layout.cast::<IDWriteTextLayout1>() {
                    let _ = l.SetCharacterSpacing(
                        0.0,
                        space,
                        0.0,
                        DWRITE_TEXT_RANGE { startPosition: 0, length: text.len() as u32 },
                    );
                }
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            // p614: a line that does not fit starts where its box starts and fades out at its end (it ended in three dots)
            let mut fade = None;
            if !style.wrap && m.width > max_w {
                if style.font != Font::Icons && !right_to_left(s) {
                    fade = end_fade(m.width, max_w, style.size, has_pictures(s));
                    if fade.is_some() {
                        let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                        m.widthIncludingTrailingWhitespace = max_w;
                    }
                } else if let Some(e) = &dots {
                    let t = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = layout.SetTrimming(&t, e);
                    let _ = layout.GetMetrics(&mut m);
                }
            }
            let (width, height) = (m.widthIncludingTrailingWhitespace, m.height);
            // animations produce a new box every frame: keep the cache from growing without bound
            if self.res.layouts.len() >= 300 {
                self.res.layouts.retain(|_, l| frame.saturating_sub(l.3) < 30);
                if self.res.layouts.len() >= 300 {
                    self.res.layouts.clear();
                }
            }
            self.res.layouts.insert(key, (layout.clone(), width, height, frame, fade));
            Some(TextLayout { layout, width, height, fade })
        }
    }

    pub fn draw_layout(&self, l: &TextLayout, x: f32, y: f32, c: Color) {
        if l.fade.is_some_and(|f| self.draw_faded(l, x, y, c, f)) {
            return;
        }
        unsafe { self.dc.DrawTextLayout(v2(x, y), &l.layout, self.brush(c), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) }
    }

    /// p614: laid-out text fading out at its end. False (nothing drawn) when it cannot be made.
    fn draw_faded(&self, l: &TextLayout, x: f32, y: f32, c: Color, f: EndFade) -> bool {
        if f.pictures {
            if !self.push_end_layer(l, x, y, f) {
                return false;
            }
            unsafe {
                self.dc.DrawTextLayout(v2(x, y), &l.layout, self.brush(c), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                self.dc.PopLayer();
            }
            return true;
        }
        let Some(b) = self.end_brush(x + f.from, x + f.to, c.alpha(self.alpha)) else { return false };
        unsafe { self.dc.DrawTextLayout(v2(x, y), &l.layout, &b, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) };
        true
    }

    /// p614: a layer over a line of text that fades out as the line's end does (`PopLayer` ends it).
    fn push_end_layer(&self, l: &TextLayout, x: f32, y: f32, f: EndFade) -> bool {
        let Some(b) = self.end_brush(x + f.from, x + f.to, Color::black(1.0)) else { return false };
        let tall = l.height.max(unsafe { l.layout.GetMaxHeight() }.min(2000.0));
        self.push_brush_layer(b, Rect::new(x - 8.0, y - 8.0, f.to + 8.0, tall + 16.0));
        true
    }

    /// p614: text on several lines in `r`, from its top: as many whole lines as there is room for, and when there is more of
    /// it, the last one fades out at its end (it was cut off, now and then through the middle of a line).
    pub fn text_fit(&mut self, s: &str, r: Rect, style: &TextStyle) {
        if s.is_empty() || style.color.a * self.alpha <= 0.001 || r.w < 1.0 {
            return;
        }
        let st = TextStyle { wrap: true, valign: Align::Start, ..*style };
        let Some(l) = self.layout(s, &st, r.w, 100_000.0) else { return };
        if l.height <= r.h + 1.0 {
            self.draw_layout(&l, r.x, r.y, st.color);
            return;
        }
        // (the last line there is whole room for: its top, its height and where it ends)
        let line = |y: f32| {
            let (mut after, mut inside) = (BOOL(0), BOOL(0));
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            if unsafe { l.layout.HitTestPoint(r.w + 1000.0, y, &mut after, &mut inside, &mut m) }.is_ok() {
                return Some((m.top, m.height, m.left + m.width));
            }
            // (p635: where that cannot be asked: the lines' heights alone, each taken to go all the way across)
            let (mut rows, mut n) = (vec![DWRITE_LINE_METRICS::default(); 400], 0);
            unsafe { l.layout.GetLineMetrics(Some(&mut rows), &mut n) }.ok()?;
            let mut top = 0.0;
            for m in &rows[..(n as usize).min(400)] {
                if y < top + m.height {
                    return Some((top, m.height, r.w));
                }
                top += m.height;
            }
            None
        };
        let Some(mut last) = line(r.h - 0.5) else { return };
        // (a line whose tails only just reach past the box is whole enough)
        let fits = |l: &(f32, f32, f32)| l.0 + l.1 <= r.h + 0.2 * l.1;
        if !fits(&last) && last.0 > 0.5 {
            let Some(up) = line(last.0 - 0.5) else { return };
            last = up;
        }
        if !fits(&last) {
            return;
        }
        if last.0 + last.1 >= l.height - 0.5 {
            self.draw_layout(&l, r.x, r.y, st.color);
            return;
        }
        let (top, tall, end) = (last.0, last.1, last.2.clamp(1.0, r.w.max(1.0)));
        if top > 0.5 {
            self.push_clip(Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, top + 2.0));
            self.draw_layout(&l, r.x, r.y, st.color);
            self.pop_clip();
        }
        self.push_clip(Rect::new(r.x - 2.0, r.y + top, r.w + 4.0, tall));
        let f = EndFade { from: end - (3.2 * st.size).min(end * 0.6), to: end, pictures: has_pictures(s) };
        if !self.draw_faded(&l, r.x, r.y, st.color, f) {
            self.draw_layout(&l, r.x, r.y, st.color);
        }
        self.pop_clip();
    }

    /// Draw text inside `r` (single line, fading out at its end when it is too long, unless style.wrap).
    pub fn text(&mut self, s: &str, r: Rect, style: &TextStyle) {
        if s.is_empty() || style.color.a * self.alpha <= 0.001 {
            return;
        }
        if let Some(l) = self.layout(s, style, r.w, r.h) {
            // over the glass the screen behind can be any colour: a thin dark outline keeps the text
            // readable on light and busy backgrounds alike
            if self.res.halo_y.is_some_and(|y| r.y + r.h * 0.5 > y) {
                let halo = Color::black(0.6 * style.color.a);
                let d = 0.9;
                for (dx, dy) in [(-d, 0.0), (d, 0.0), (0.0, -d), (0.0, d)] {
                    self.draw_layout(&l, r.x + dx, r.y + dy, halo);
                }
            }
            if self.shade > 0.0 && style.size <= SHADE_MAX && style.color.r.min(style.color.g).min(style.color.b) > 0.7
            {
                self.text_shade(&l, r, style);
            }
            // (p629: white words on light glass have it too, the more the lighter the glass is)
            let drop = self.drop.max(light_edge());
            if drop > 0.01 && style.color.r.min(style.color.g).min(style.color.b) > 0.6 {
                // (the words themselves twice, close under them: an edge, not a dark patch round them)
                for (dy, a) in [(1.5, 0.16), (0.7, 0.30)] {
                    self.draw_layout(&l, r.x, r.y + dy, Color::black(a * drop * style.color.a));
                }
            }
            self.draw_layout(&l, r.x, r.y, style.color);
        }
    }

    /// The soft shade behind one line (or block) of small light words: darkest under the words, gone a few points past them, so
    /// it never shows as a shape of its own. One small picture, its middle drawn out to the words' width.
    fn text_shade(&mut self, l: &TextLayout, r: Rect, style: &TextStyle) {
        if self.res.text_shade.is_none() {
            self.res.text_shade = make_text_shade(&self.res.dc);
        }
        let Some(bmp) = &self.res.text_shade else { return };
        let at = |a: Align, from: f32, room: f32, size: f32| match a {
            Align::Start => from,
            Align::Center => from + (room - size) * 0.5,
            Align::End => from + room - size,
        };
        let (w, h) = (l.width.min(r.w), l.height);
        let (x, y) = (at(style.align, r.x, r.w, w), at(style.valign, r.y, r.h, h));
        let (px, py) = (style.size * 1.2, style.size * 0.8);
        let cap = px + (w * 0.5).min(style.size * 0.5);
        let n = SHADE_N as f32;
        let xs = [x - px, x - px + cap, x + w + px - cap, x + w + px];
        let from = [0.0, n * 0.5 - 0.5, n * 0.5 + 0.5, n];
        // (fainter words need it as much: only words fading in or out bring it with them)
        // (p616: none behind dark words: each button goes by its own)
        let opacity = self.shade * (1.0 - ink()) * shade_need() * (style.color.a * 2.0).min(1.0) * self.alpha;
        if opacity <= 0.002 {
            return;
        }
        for i in 0..3 {
            if xs[i + 1] - xs[i] <= 0.01 {
                continue;
            }
            let d = D2D_RECT_F { left: xs[i], top: y - py, right: xs[i + 1], bottom: y + h + py };
            let s = D2D_RECT_F { left: from[i], top: 0.0, right: from[i + 1], bottom: n };
            unsafe {
                self.dc.DrawBitmap(bmp, Some(&d), opacity, D2D1_INTERPOLATION_MODE_LINEAR, Some(&s), None);
            }
        }
    }

    /// Text in `style.color` with a soft band of `hi` centred on x = `cx`,
    /// fading out over `half` on each side (the loading-label shimmer).
    pub fn text_shimmer(&mut self, s: &str, r: Rect, style: &TextStyle, hi: Color, cx: f32, half: f32) {
        if s.is_empty() || half <= 0.0 {
            return;
        }
        let Some(l) = self.layout(s, style, r.w, r.h) else { return };
        let base = d2c(style.color.alpha(self.alpha));
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: base },
            D2D1_GRADIENT_STOP { position: 0.5, color: d2c(hi.alpha(self.alpha)) },
            D2D1_GRADIENT_STOP { position: 1.0, color: base },
        ];
        let props =
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(cx - half, 0.0), endPoint: v2(cx + half, 0.0) };
        unsafe {
            let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(brush) = self.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            let cut = l.fade.is_some_and(|f| self.push_end_layer(&l, r.x, r.y, f));
            self.dc.DrawTextLayout(v2(r.x, r.y), &l.layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            if cut {
                self.dc.PopLayer();
            }
        }
    }

    /// Width/height of a single line of text.
    pub fn measure(&mut self, s: &str, style: &TextStyle) -> (f32, f32) {
        let st = TextStyle { wrap: false, ..*style };
        match self.layout(s, &st, 10_000.0, 1_000.0) {
            Some(l) => (l.width, l.height),
            None => (0.0, 0.0),
        }
    }

    /// Height of wrapped text in the given width.
    pub fn measure_wrapped(&mut self, s: &str, style: &TextStyle, w: f32) -> f32 {
        let st = TextStyle { wrap: true, valign: Align::Start, ..*style };
        self.layout(s, &st, w, 100_000.0).map(|l| l.height).unwrap_or(0.0)
    }

    /// Draw a glyph from the system icon font, centered in `r`.
    #[allow(dead_code)]
    pub fn glyph(&mut self, ch: char, r: Rect, size: f32, c: Color) {
        let st = TextStyle {
            size,
            weight: 400,
            color: c,
            font: Font::Icons,
            align: Align::Center,
            valign: Align::Center,
            wrap: false,
            lead: 0.0,
        };
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        if let Some(l) = self.layout(s, &st, r.w.max(size * 2.0), r.h.max(size * 2.0)) {
            let x = r.cx() - r.w.max(size * 2.0) * 0.5;
            let y = r.cy() - r.h.max(size * 2.0) * 0.5;
            self.draw_layout(&l, x, y, c);
        }
    }

    pub fn icon(&mut self, icon: Icon, r: Rect, c: Color) {
        icons::draw(self, icon, r, c);
    }

    /// p633: a symbol filled in, as those in Apple's Control Center (the sun, the speaker and the moon; the others as `icon`).
    pub fn icon_solid(&mut self, icon: Icon, r: Rect, c: Color) {
        icons::draw_solid(self, icon, r, c);
    }

    /// An icon in exactly the colour given, even in the monochrome look.
    pub fn icon_keep(&mut self, icon: Icon, r: Rect, c: Color) {
        icons::draw_keep(self, icon, r, c);
    }

    /// p629: the symbol `now`, which was `was` until a moment ago (`k` 0 - 1: how far the change is; see `motion::symbol`): the old one goes,
    /// smaller and fainter, and the new one comes up in its place, as Apple's do (its "Replace").
    pub fn icon_to(&mut self, was: Option<Icon>, now: Icon, k: f32, r: Rect, c: Color) {
        let Some(was) = was.filter(|_| k < 1.0) else { return self.icon(now, r, c) };
        let a = self.alpha;
        for (icon, t) in [(was, 1.0 - k / 0.65), (now, (k - 0.20) / 0.80)] {
            let t = t.clamp(0.0, 1.0);
            if t > 0.004 {
                self.alpha = a * t;
                let prev = self.push_scale(0.62 + 0.38 * t, r.cx(), r.cy());
                self.icon(icon, r, c);
                self.pop_local(prev);
            }
        }
        self.alpha = a;
    }

    /// p629: words that were `was` until a moment ago (see `motion::words`): the old ones go first, then the new ones come.
    pub fn text_to(&mut self, was: Option<&str>, now: &str, k: f32, r: Rect, style: &TextStyle) {
        let Some(was) = was.filter(|_| k < 1.0) else { return self.text(now, r, style) };
        let a = self.alpha;
        for (s, t) in [(was, 1.0 - k / 0.50), (now, (k - 0.35) / 0.65)] {
            self.alpha = a * t.clamp(0.0, 1.0);
            self.text(s, r, style);
        }
        self.alpha = a;
    }

    // -- notch shadow -------------------------------------------------------

    /// A soft shadow that follows the notch's own outline: a stack of many thin rings, each the notch
    /// grown a little more, with the notch itself cut out (so the shadow never darkens the glass and
    /// there is no gap). The rings' opacities add up to a smooth Gaussian-like falloff, and the whole
    /// shadow fades to nothing toward the top edge so it has no hard corners there.
    pub fn notch_shadow(&self, body: Rect, radius: f32, ear: f32, opacity: f32) {
        if crate::ui::island() {
            return;
        }
        if opacity <= 0.004 || body.w <= 4.0 || body.h <= 4.0 {
            return;
        }
        let (x0, x1) = (body.x, body.right());
        let h = body.h.max(1.0);
        let r0 = radius.min(body.w * 0.5).min(h - ear.min(h * 0.5)).max(0.0);
        let e = ear.min(h * 0.5).max(0.0);
        let alcove = crate::ui::look_alcove() && r0 * 2.0 < body.w - 0.5;
        let (ex, ey, tp, _, en) = if alcove {
            (e, (e * ear_tall(h)).min(h * 0.5), wall_taper(h), CORNER_N, EAR_N)
        } else {
            (e, e, 0.0, 2.0, EAR_SMOOTH_N)
        };
        // p593: the usual look has Apple's smooth corners (as `notch_path` draws them)
        let (r, cn) = if alcove { (r0.min(h - ey).max(0.0), 0.0) } else { notch_corner(body.w, h, radius, ear) };
        let cn = if alcove { corner_n(r) } else { cn };
        // the notch itself (the same 20 steps as `notch_path`), walked backwards so it cuts a hole out of each ring
        let hole: Vec<(f32, f32)> = notch_outline(x0, x1, h, r, ex, ey, tp, cn, en, 20).into_iter().rev().collect();
        const LAYERS: usize = 24;
        const SPREAD: f32 = 28.0;
        let sigma = SPREAD / 2.0;
        // how dark the shadow is in ring `k` (1 = next to the notch); nothing beyond the last ring
        let target = |k: usize| -> f32 {
            if k > LAYERS {
                return 0.0;
            }
            let d = SPREAD * (k as f32 - 0.5) / LAYERS as f32;
            opacity * (-0.5 * (d / sigma).powi(2)).exp()
        };
        // toward the top edge the shadow thins out to nothing
        let ramp = (h * 0.45).clamp(12.0, 70.0);
        for k in 1..=LAYERS {
            let a = 1.0 - (1.0 - target(k)) / (1.0 - target(k + 1));
            if a <= 0.0015 {
                continue;
            }
            let d = SPREAD * k as f32 / LAYERS as f32;
            // a little more room below than at the sides, like a light from above
            let outer = notch_outline(x0 - d, x1 + d, h + d * 1.2, r + d, ex, ey, tp, cn, en, 8);
            let Some(g) = self.path(|b| {
                for pts in [&outer, &hole] {
                    let mut it = pts.iter();
                    if let Some(&(x, y)) = it.next() {
                        b.move_to(x, y);
                        for &(x, y) in it {
                            b.line_to(x, y);
                        }
                    }
                }
            }) else {
                continue;
            };
            self.fill_geometry_vgrad(&g, 0.0, ramp, &[(0.0, Color::black(0.0)), (1.0, Color::black(a))]);
        }
    }

    // -- shadow -------------------------------------------------------------

    /// Soft outer shadow around a rounded rect, drawn as a 9-slice of one
    /// small precomputed bitmap (cheap, and no per-size geometry caches).
    pub fn shadow(&mut self, r: Rect, radius: f32, opacity: f32) {
        if opacity * self.alpha <= 0.002 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        // Alcove: squircle corners, so the shadow follows the notch's own corners
        let sq = crate::ui::look_alcove();
        if sq && self.res.shadow_sq.is_none() {
            self.res.shadow_sq = make_shadow_bitmap(&self.res.dc, 3.1);
        }
        if !sq && self.res.shadow.is_none() {
            self.res.shadow = make_shadow_bitmap(&self.res.dc, 2.0);
        }
        let Some(bmp) = (if sq { &self.res.shadow_sq } else { &self.res.shadow }) else { return };
        let src_corner = (SHADOW_R + SHADOW_B) * SHADOW_SCALE;
        let size = 2.0 * src_corner + 2.0;
        // destination corner scales with the current corner radius
        let dst_corner = (radius.max(1.0) + SHADOW_B).min(r.w * 0.5 + SHADOW_B).min(r.h * 0.5 + SHADOW_B);
        // (p617: drawn smaller for smaller corners, its fall is shorter by as much. It was always put a whole fall away from
        // the shape, so round small corners it began up to ten dips outside the shape: a dark line with a light gap)
        let k = (dst_corner / (SHADOW_R + SHADOW_B)).min(1.0);
        let outer = r.expand(SHADOW_B * k);
        let xs_d = [outer.x, outer.x + dst_corner, outer.right() - dst_corner, outer.right()];
        let ys_d = [outer.y, outer.y + dst_corner, outer.bottom() - dst_corner, outer.bottom()];
        let xs_s = [0.0, src_corner, size - src_corner, size];
        for i in 0..3 {
            for j in 0..3 {
                let d = D2D_RECT_F { left: xs_d[i], top: ys_d[j], right: xs_d[i + 1], bottom: ys_d[j + 1] };
                if d.right <= d.left || d.bottom <= d.top {
                    continue;
                }
                let s = D2D_RECT_F { left: xs_s[i], top: xs_s[j], right: xs_s[i + 1], bottom: xs_s[j + 1] };
                unsafe {
                    self.dc.DrawBitmap(
                        bmp,
                        Some(&d),
                        opacity * self.alpha,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&s),
                        None,
                    );
                }
            }
        }
    }

    /// p627: the shadow of the rounded rect `r`, `sigma` soft (logical units; filled inside: clip the inside away). Its picture is worked out
    /// small, a few thousand pixels, once for each shape: a large shape's straight sides are one stretched line of it.
    pub fn shadow_soft(&mut self, r: Rect, rad: f32, sigma: f32, opacity: f32) {
        if opacity * self.alpha <= 0.002 || r.w <= 1.0 || r.h <= 1.0 || sigma < 0.5 {
            return;
        }
        // (one pixel of it, how far it reaches past the shape, and the largest shape that is not stretched)
        let cell = sigma / SOFT_CELLS;
        let pad = (3.0 * SOFT_CELLS).ceil() * cell;
        let rad = rad.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        let most = 2.0 * (rad + pad) + 2.0 * cell;
        let (w, h) = (r.w.min(most), r.h.min(most));
        let q = |v: f32| (v * 2.0).round() as i32;
        let key = [q(w), q(h), q(rad), q(sigma)];
        let at = match self.res.shadows.iter().position(|s| s.0 == key) {
            Some(i) => i,
            None => {
                let Some(b) = make_soft_shadow(&self.res.dc, (w, h), rad, cell, pad) else { return };
                if self.res.shadows.len() >= 6 {
                    self.res.shadows.remove(0);
                }
                self.res.shadows.push((key, b));
                self.res.shadows.len() - 1
            }
        };
        let bmp = self.res.shadows[at].1.clone();
        let size = unsafe { bmp.GetPixelSize() };
        // (the middle that is stretched, if the shape is larger than its picture)
        let split = |from: f32, len: f32, own: f32, n: f32| {
            let o = from - pad;
            if len <= own {
                vec![(o, o + len + 2.0 * pad, 0.0, n)]
            } else {
                let half = (n * 0.5).floor();
                let side = half * (own + 2.0 * pad) / n;
                let end = o + len + 2.0 * pad;
                vec![(o, o + side, 0.0, half), (o + side, end - side, half, half), (end - side, end, n - half, n)]
            }
        };
        let (xs, ys) = (split(r.x, r.w, w, size.width as f32), split(r.y, r.h, h, size.height as f32));
        for x in &xs {
            for y in &ys {
                let d = D2D_RECT_F { left: x.0, top: y.0, right: x.1, bottom: y.1 };
                // (a stretched line: the middle of a pixel, the same all the way)
                let mid = |a: f32, b: f32| if a == b { (a - 0.01, b + 0.01) } else { (a, b) };
                let ((l, rt), (t, b)) = (mid(x.2, x.3), mid(y.2, y.3));
                let s = D2D_RECT_F { left: l, top: t, right: rt, bottom: b };
                if d.right <= d.left || d.bottom <= d.top {
                    continue;
                }
                unsafe {
                    self.dc.DrawBitmap(
                        &bmp,
                        Some(&d),
                        opacity * self.alpha,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&s),
                        None,
                    );
                }
            }
        }
    }

    /// p554: a wide, soft shadow of the rounded rect `r` (filled inside: draw it where the inside is covered or clipped
    /// away). Its own picture, so the fall is never squeezed: `WIDE_B` long whatever the size.
    pub fn shadow_wide(&mut self, r: Rect, opacity: f32) {
        if opacity * self.alpha <= 0.002 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        if self.res.shadow_wide.is_none() {
            self.res.shadow_wide = make_wide_shadow(&self.res.dc);
        }
        let Some(bmp) = &self.res.shadow_wide else { return };
        let src_corner = WIDE_R + WIDE_B;
        let size = 2.0 * src_corner + 2.0;
        let dst_corner = src_corner.min(r.w * 0.5 + WIDE_B).min(r.h * 0.5 + WIDE_B);
        let outer = r.expand(WIDE_B);
        let xs_d = [outer.x, outer.x + dst_corner, outer.right() - dst_corner, outer.right()];
        let ys_d = [outer.y, outer.y + dst_corner, outer.bottom() - dst_corner, outer.bottom()];
        let xs_s = [0.0, src_corner, size - src_corner, size];
        for i in 0..3 {
            for j in 0..3 {
                let d = D2D_RECT_F { left: xs_d[i], top: ys_d[j], right: xs_d[i + 1], bottom: ys_d[j + 1] };
                if d.right <= d.left || d.bottom <= d.top {
                    continue;
                }
                let s = D2D_RECT_F { left: xs_s[i], top: xs_s[j], right: xs_s[i + 1], bottom: xs_s[j + 1] };
                unsafe {
                    self.dc.DrawBitmap(
                        bmp,
                        Some(&d),
                        opacity * self.alpha,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&s),
                        None,
                    );
                }
            }
        }
    }

    // -- images -------------------------------------------------------------

    /// Draw an image "aspect fill" into `r` with rounded corners.
    /// Drop the GPU copy of an image that will not be drawn again (live camera frames).
    pub fn forget_image(&mut self, id: u64) {
        self.res.bitmaps.remove(&id);
    }

    /// Draw an image as a circle of radius `rad` around (cx, cy), turned by `angle` radians.
    pub fn image_disc(&mut self, img: &ImageData, cx: f32, cy: f32, rad: f32, angle: f32) {
        if rad <= 0.5 {
            return;
        }
        let frame = self.res.frame;
        if !self.res.bitmaps.contains_key(&img.id) {
            let Some(cb) = self.create_bitmap(img) else { return };
            self.res.bitmaps.insert(img.id, cb);
        }
        let cb = self.res.bitmaps.get_mut(&img.id).unwrap();
        cb.last_used = frame;
        let (iw, ih) = (cb.w as f32, cb.h as f32);
        let s = (2.0 * rad / iw).max(2.0 * rad / ih);
        let (sn, cs) = (angle.sin() * s, angle.cos() * s);
        // image centre lands on (cx, cy); the whole picture turns with the record
        let m = Matrix3x2 {
            M11: cs,
            M12: sn,
            M21: -sn,
            M22: cs,
            M31: cx - cs * iw * 0.5 + sn * ih * 0.5,
            M32: cy - sn * iw * 0.5 - cs * ih * 0.5,
        };
        unsafe {
            cb.brush.SetTransform(&m);
            cb.brush.SetOpacity(self.alpha);
            let el = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: rad, radiusY: rad };
            self.dc.FillEllipse(&el, &cb.brush);
        }
    }

    pub fn image(&mut self, img: &ImageData, r: Rect, radius: f32, opacity: f32) {
        self.image_zoom(img, r, radius, opacity, 1.0);
    }

    /// Like `image`, but `zoom` picks how much of the picture is shown: 1.0 fills the box (the
    /// edges are cropped), 0.0 shows the whole picture (dark bars may remain), values between mix.
    pub fn image_zoom(&mut self, img: &ImageData, r: Rect, radius: f32, opacity: f32, zoom: f32) {
        if r.w <= 0.5 || r.h <= 0.5 {
            return;
        }
        let frame = self.res.frame;
        if !self.res.bitmaps.contains_key(&img.id) {
            let Some(cb) = self.create_bitmap(img) else { return };
            self.res.bitmaps.insert(img.id, cb);
        }
        let cb = self.res.bitmaps.get_mut(&img.id).unwrap();
        cb.last_used = frame;
        let (iw, ih) = (cb.w as f32, cb.h as f32);
        // centered; zoom 1 = cover (fills r), zoom 0 = contain (the whole picture)
        let (cover, contain) = ((r.w / iw).max(r.h / ih), (r.w / iw).min(r.h / ih));
        let s = contain + (cover - contain) * zoom.clamp(0.0, 1.0);
        let ox = r.x + (r.w - iw * s) * 0.5;
        let oy = r.y + (r.h - ih * s) * 0.5;
        // only the part of the box the picture really covers is filled
        let x0 = r.x.max(ox);
        let y0 = r.y.max(oy);
        let x1 = r.right().min(ox + iw * s);
        let y1 = r.bottom().min(oy + ih * s);
        if x1 - x0 <= 0.5 || y1 - y0 <= 0.5 {
            return;
        }
        let area = Rect::new(x0, y0, x1 - x0, y1 - y0);
        let m = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: ox, M32: oy };
        unsafe {
            cb.brush.SetTransform(&m);
            cb.brush.SetOpacity(opacity * self.alpha);
            let rad = radius.min(area.w * 0.5).min(area.h * 0.5);
            if rad <= 0.25 {
                self.dc.FillRectangle(&rf(area), &cb.brush);
                return;
            }
            // p593: smooth corners, the shape kept on the GPU per size (the picture's brush moved to match)
            let brush: ID2D1Brush = cb.brush.clone().into();
            let key: RKey = (40, q(area.w), q(area.h), q(rad), 0);
            let (ox, oy) = (area.x + (area.w - uq(key.1)) * 0.5, area.y + (area.h - uq(key.2)) * 0.5);
            let mm = Matrix3x2 { M31: m.M31 - ox, M32: m.M32 - oy, ..m };
            cb.brush.SetTransform(&mm);
            self.fill_cached_with(key, ox, oy, &brush, |b| {
                b.smooth_rounded_rect(Rect::new(0.0, 0.0, uq(key.1), uq(key.2)), uq(key.3))
            });
        }
    }

    /// A picture stretched over `dest`, showing only the rounded rectangle `clip` of it. The picture stays
    /// where it is while `clip` changes size, so a growing card uncovers more of the same picture.
    pub fn image_window(&mut self, img: &ImageData, dest: Rect, clip: Rect, radius: f32, opacity: f32) {
        if dest.w <= 0.5 || dest.h <= 0.5 || clip.w <= 0.5 || clip.h <= 0.5 {
            return;
        }
        let frame = self.res.frame;
        if !self.res.bitmaps.contains_key(&img.id) {
            let Some(cb) = self.create_bitmap(img) else { return };
            self.res.bitmaps.insert(img.id, cb);
        }
        let cb = self.res.bitmaps.get_mut(&img.id).unwrap();
        cb.last_used = frame;
        let m = Matrix3x2 {
            M11: dest.w / cb.w as f32,
            M12: 0.0,
            M21: 0.0,
            M22: dest.h / cb.h as f32,
            M31: dest.x,
            M32: dest.y,
        };
        unsafe {
            cb.brush.SetTransform(&m);
            cb.brush.SetOpacity(opacity * self.alpha);
            let rad = radius.min(clip.w * 0.5).min(clip.h * 0.5);
            if rad <= 0.25 {
                self.dc.FillRectangle(&rf(clip), &cb.brush);
                return;
            }
            // p593: smooth corners (see `image_zoom`)
            let brush: ID2D1Brush = cb.brush.clone().into();
            let key: RKey = (40, q(clip.w), q(clip.h), q(rad), 0);
            let (ox, oy) = (clip.x + (clip.w - uq(key.1)) * 0.5, clip.y + (clip.h - uq(key.2)) * 0.5);
            let mm = Matrix3x2 { M31: m.M31 - ox, M32: m.M32 - oy, ..m };
            cb.brush.SetTransform(&mm);
            self.fill_cached_with(key, ox, oy, &brush, |b| {
                b.smooth_rounded_rect(Rect::new(0.0, 0.0, uq(key.1), uq(key.2)), uq(key.3))
            });
        }
    }

    /// p617: a shape filled with a picture that lies stretched over `dest`.
    pub fn image_in(&mut self, img: &ImageData, dest: Rect, g: &ID2D1Geometry, opacity: f32) {
        if !self.res.bitmaps.contains_key(&img.id) {
            let Some(cb) = self.create_bitmap(img) else { return };
            self.res.bitmaps.insert(img.id, cb);
        }
        let frame = self.res.frame;
        let Some(cb) = self.res.bitmaps.get_mut(&img.id) else { return };
        cb.last_used = frame;
        let (sx, sy) = (dest.w / cb.w as f32, dest.h / cb.h as f32);
        let m = Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: dest.x, M32: dest.y };
        unsafe {
            cb.brush.SetTransform(&m);
            cb.brush.SetOpacity(opacity * self.alpha);
            self.dc.FillGeometry(g, &cb.brush, None);
        }
    }

    fn create_bitmap(&self, img: &ImageData) -> Option<CachedBitmap> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            let bmp = self
                .res
                .dc
                .CreateBitmap(
                    D2D_SIZE_U { width: img.width, height: img.height },
                    Some(img.pixels.as_ptr() as *const _),
                    img.width * 4,
                    &props,
                )
                .ok()?;
            let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            };
            let brush = self.res.dc.CreateBitmapBrush(&bmp, Some(&bprops), None).ok()?;
            Some(CachedBitmap { brush, w: img.width, h: img.height, last_used: self.res.frame })
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshots: a finished piece of UI kept as one GPU picture
// ---------------------------------------------------------------------------

/// A piece of UI drawn once into an off-screen picture. While the notch opens, closes or
/// switches pages, the content does not change, so it is drawn once and then only moved and
/// faded (one rectangle fill per frame) instead of being laid out and drawn again every frame.
pub struct Snapshot {
    brush: ID2D1BitmapBrush1,
    /// The same picture at a quarter of the size; drawn stretched back up it is a soft blur.
    soft: Option<ID2D1BitmapBrush1>,
    /// The same picture at half and at an eighth of the size (lighter and heavier blur).
    half: Option<ID2D1BitmapBrush1>,
    far: Option<ID2D1BitmapBrush1>,
    /// Where the picture sits, in logical units (snapped to whole device pixels).
    pub rect: Rect,
    pub key: u64,
    pub born: std::time::Instant,
    /// The pictures behind the brushes (full size, then half, quarter, eighth) and the size in
    /// device pixels, so a strip that is redrawn often reuses them instead of allocating again.
    bufs: Vec<ID2D1Bitmap1>,
    px: (u32, u32),
    /// The strip with its blur already blended in (see `Res::bake_band`).
    baked: Option<(ID2D1Bitmap1, ID2D1BitmapBrush1)>,
    /// The full-size picture itself (the one behind `brush`).
    src: ID2D1Bitmap1,
    /// Smaller copies for blurring: entry k is the picture at 1/2^(k+1) of its size (made when first needed).
    mips: Vec<ID2D1Bitmap1>,
    /// Where a blur is drawn into, and the part of it that holds this frame's blur (width, height in px).
    blur: Option<ID2D1Bitmap1>,
    blur_used: Option<(u32, u32)>,
}

/// The glass rim as one small picture (see `refract`), and where it sits in logical units.
pub struct RimPic {
    bmp: ID2D1Bitmap1,
    pub rect: Rect,
    step: usize,
    /// The part of the picture that holds the rim (the picture itself is rounded up to a multiple
    /// of 64, so one picture fits many slightly different sizes), and the picture's own size.
    used: (u32, u32),
    cap: (u32, u32),
    pool: RimPool,
}

impl Drop for RimPic {
    /// A picture that is no longer shown goes back to the pool to be filled again.
    fn drop(&mut self) {
        if let Ok(mut pool) = self.pool.lock() {
            pool.retain(|e| (e.0, e.1) == self.cap);
            if pool.len() < 2 {
                pool.push((self.cap.0, self.cap.1, self.bmp.clone()));
            }
        }
    }
}

impl Res {
    /// Upload premultiplied BGRA pixels (`w` x `h`, at (`x0`, `y0`) in window pixels) as a picture.
    /// The picture is taken from the pool when one of the right size is spare, and only the rim's
    /// pixels are copied into it.
    pub fn rim_pic(&self, x0: i32, y0: i32, w: usize, h: usize, step: usize, px: &[u32], scale: f32) -> Option<RimPic> {
        if w == 0 || h == 0 || px.len() < w * h || w > 4096 || h > 4096 {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        let up = |v: usize| (v.div_ceil(64) * 64) as u32;
        let cap = (up(w), up(h));
        let used = (w as u32, h as u32);
        unsafe {
            let data = px.as_ptr() as *const std::ffi::c_void;
            let pitch = (w * 4) as u32;
            let region = D2D_RECT_U { left: 0, top: 0, right: used.0, bottom: used.1 };
            let spare = self
                .rim_pool
                .lock()
                .ok()
                .and_then(|mut p| p.iter().position(|e| (e.0, e.1) == cap).map(|i| p.swap_remove(i).2));
            let bmp = match spare {
                Some(b) if b.CopyFromMemory(Some(&region), data, pitch).is_ok() => b,
                _ => {
                    let b = self.dc.CreateBitmap(D2D_SIZE_U { width: cap.0, height: cap.1 }, None, 0, &props).ok()?;
                    b.CopyFromMemory(Some(&region), data, pitch).ok()?;
                    b
                }
            };
            let k = step.max(1) as f32;
            Some(RimPic {
                bmp,
                rect: Rect::new(x0 as f32 / scale, y0 as f32 / scale, w as f32 * k / scale, h as f32 * k / scale),
                step,
                used,
                cap,
                pool: self.rim_pool.clone(),
            })
        }
    }
}

/// Settings -> "Glass: rim glow": a very faint glow from every glass rim into the glass, where the rim is lit (Apple's
/// Control Center buttons). Off: nothing more is drawn.
static RIM_GLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns the rims' glow on or off.
pub fn set_rim_glow(on: bool) {
    RIM_GLOW.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Settings -> "Glass: rim glow strength": how strong the glow is (1 = as faint as Apple's; 0 - 3).
static RIM_GLOW_K: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F93_3333); // 1.15

/// Sets how strong the rims' glow is.
pub fn set_rim_glow_k(k: f32) {
    let k = if k.is_finite() { k.clamp(0.0, 3.0) } else { 1.15 };
    RIM_GLOW_K.store(k.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// The rims that already glow in the picture being drawn now (its drawing, its frame, each rim's place in device
    /// px): a rim drawn with several lines glows once.
    static GLOWN: std::cell::RefCell<(usize, u64, Vec<[f32; 4]>)> = const { std::cell::RefCell::new((0, 0, Vec::new())) };
}

/// The glow's rings, from the rim inward: how far in (px) and how bright where the rim is brightest. Faint: the four
/// together lift the glass by about 6% right at the rim, fading to nothing 5 px in.
const GLOW_RINGS: [(f32, f32); 4] = [(0.6, 0.05), (1.2, 0.03), (1.8, 0.016), (2.4, 0.006)];

/// p564: rims a lot thinner: every outline of light (and the dock's and the launcher's rims) is drawn about half as wide
/// as it is asked for, never under half a px (and never wider than asked).
pub const RIM_THIN: f32 = 0.5;

/// p564: how wide a rim asked to be `w` wide is drawn.
/// p568: as wide as asked while the Control Center draws (its rims as they were before 564).
pub fn rim_w(w: f32) -> f32 {
    if full_rims() {
        return w;
    }
    (w * RIM_THIN).max(0.5).min(w)
}

thread_local! {
    /// p568: rims drawn as they were before 564 (as wide as asked, the fuller glow inside the edge, the brighter glass
    /// line): on only while the Control Center draws.
    static FULL_RIMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p623: Apple's own rim, read off its Control Center along every direction round its buttons (over what lies beside the rim). The
/// light is one line, brightest along the top and the foot, thinner and thinner as the edge turns, and all but gone at the sides: it
/// never stops with an end to it. The dark line lies outside it, only where the edge faces sideways, and moves the light one pixel in. It
/// has no glow any more (p618: that (0.52 / 0.20 and 11 dips) was too much, and what was left of it still was).
///
/// p627: measured once more, straight across Apple's rims (21 places on three of its Control Centers, over blue and over brown), with the
/// softness of the pictures themselves (0.35 to 0.45 points, read off the round white signs in them) taken out again: a soft line, brightest
/// right in its middle and nothing at both its sides (as asked: "peaks at the middle of the line while ours is uniform"), a point and a half
/// wide, and a faint glow that goes on from it for five points or so. The foot is as the top, and so is all glass.
/// The dark line down the sides (60 places on six pictures) is one point wide too, soft at both its edges, with no glow. Apple's takes a
/// sixth of full brightness off every colour there, about 42 % of what most glass has; just inside it the light goes on, all but gone.
/// (All of it is drawn 0.85 strong, see `menubar::cc_rim`: that is made up for here.)
/// p633: and once more, pixel by pixel on 37 flat tops and feet of its buttons (two sharp pictures and three frames of films): the line is not
/// soft across. Nothing at all before the edge, then at once all of its light (112 of 255), after half a point a good half (64), after a
/// whole one only the glow (20). Ours rose to a middle and fell again, half a point further out: over white that made it look thicker.
const RIM_LINE: f32 = 0.37 / 0.85;
/// (points)
const RIM_WIDE: f32 = 1.5;
/// p633: half a point of Apple's in ours, and how much of the line's light is there in the second one.
const RIM_STEP: (f32, f32) = (0.63, 0.48);
/// p630: the glow as Apple's by depth, from its Control Center against the bare desktop behind it (25, 19, 14, 11, 8, 5, 3 and 1 of 255 from 1.4 to
/// 7.3 points in, the same over a dark page): half as strong again as it was. It is a good part of what makes its buttons look thick.
const RIM_HALO: [(f32, f32); 2] = [(0.090 / 0.85, 1.9), (0.012 / 0.85, 5.0)];
const RIM_SHADE: f32 = 0.60 / 0.85;
/// p634: the dark line, once more, at Apple's own size and pixel on pixel, on 60 sides in five pictures: it is half a point wide (this much in
/// ours) and lies just outside the edge, not on it; the light begins right inside it, at the edge. (Ours lay inside, a point wide and half as
/// dark, and pushed the light in.)
const RIM_OUT: f32 = 0.62;
/// How much of the light is left at the very side, beside the dark line.
const RIM_LAST: f32 = 0.07;

/// p625: Apple's light, measured again as asked from two of its Control Centers, p627: and from four more (over black, a sky, a forest, blue
/// and violet: round buttons, the corners of the pills and of the big tiles, every 15 degrees). How much of it is there where the edge
/// faces `u` toward straight up or down (1: right at it): all of it along the straight top and foot, 82 % at 15 degrees round, 56 at 30,
/// 34 at 45, 19 at 60, 10 at 75 and a last 7 at the side. The same on every shape, and all of it inside the edge.
/// (p623 was half as bright again round the corner. p624: as asked, more than once: the light never spills over a corner
/// and had none there at all; what Apple's never does is spill over the edge, and neither does this: `no_rim_spills_over_the_edge`.)
/// p627: Apple's own rim again, light and dark, as asked: the light never past the edge in any of its pictures, nor here.
/// Along the line it is brightest where the edge is quite flat, the middle of a button's top and foot: see `rim_flat`; this is all but that.
fn rim_lit(u: f32) -> f32 {
    let t = turned(u);
    (t.powf(1.75) + 1.4 * t.powi(6) * (1.0 - t) + RIM_LAST * (1.0 - t)) * rim_bent(t)
}

/// p627: as asked ("apples rims light peaks at the middle of the line"): on every one of Apple's shapes (15 pills, 6 wide ones, 5 big tiles, 15
/// round ones) the light has all of its strength only where the edge is flat, and as soon as it has bent away from there, by a tenth of a
/// point, 82 % of it. So the middle third of a pill's top is the brightest, all of a slider's but its ends, and of a circle a short
/// piece right at the top. From 20 degrees round on it is less and less so, and at 45 not at all.
fn rim_bent(t: f32) -> f32 {
    let k = ((0.78 - t) / 0.28).clamp(0.0, 1.0);
    0.82 + 0.18 * k * k * (3.0 - 2.0 * k)
}

/// How much of the light is there where the edge has bent `d` points away from flat, and faces `u` toward straight up or down.
fn rim_flat(u: f32, d: f32) -> f32 {
    let bent = rim_bent(turned(u));
    1.0 + (1.0 / bent - 1.0) * (-(d / 0.06) * (d / 0.06)).exp()
}

/// p625: how much of the dark line is there where the edge faces `v` sideways, from the same pictures (p627: and the four more: it ends
/// sooner round the corner than ours did): all of it at the side, 60 % at 15 degrees round, 32 at 30, 14 at 45, 5 at 60, none under the
/// light along the top. A line, no glow, outside the light where both are.
/// p634: and pixel on pixel: 6 % at 25 degrees round from the top, 20 at 40, 43 at 55, 64 at 70.
fn rim_shade(v: f32) -> f32 {
    turned(v).powf(1.9)
}

/// How far the edge has turned from facing (`u` = 1) to a quarter round (0): 1 to 0, evenly.
fn turned(u: f32) -> f32 {
    1.0 - u.clamp(0.0, 1.0).acos() / std::f32::consts::FRAC_PI_2
}

/// p625: how much of the rim's light is painted over the glass instead of added to it. None: Apple's adds the same to red, green and
/// blue (measured over a blue, a brown and a violet wallpaper), so the glass keeps its colour and the light over it is violet over violet,
/// blue over blue. (0.38 before: the colour washed out toward white.)
const PAINTED: f32 = 0.0;

/// p625: how wide the picture of the light under the pointer is.
const SHINE: usize = 128;

/// p625: how much of that light is there `t` from its middle (0) to its end (1): a small bright heart and a wide soft glow round it,
/// with no point in the middle and no edge at the end.
fn shine(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    0.55 * (1.0 - t * t).powi(3) + 0.45 * (-(t / 0.24) * (t / 0.24)).exp() * (1.0 - t)
}

/// p625: that light as a picture: plain light with nothing under it (its alpha is 0), so it is only ever added to what it lies on.
fn shine_pixels() -> Vec<u32> {
    let c = SHINE as f32 * 0.5;
    (0..SHINE * SHINE)
        .map(|i| {
            let (x, y) = ((i % SHINE) as f32 + 0.5 - c, (i / SHINE) as f32 + 0.5 - c);
            // (gone before the picture ends: its last pixels are what lies outside it)
            (shine(x.hypot(y) / (c - 1.0)) * 255.0 + 0.5) as u32 * 0x01_01_01
        })
        .collect()
}

/// p625: how bright the line down the sides is over something very dark, where a dark one would not show: glass over a black window had
/// no end to it there (p624 made all of the glass grey for that).
const DEEP_SIDE: f32 = 0.18;

thread_local! {
    /// p625: how much of that light line there is in what is drawn now (0: the dark one, 1: the light one).
    static DEEP: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    /// The rim worked out now is the one with it.
    static DEEP_RIMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p625: the glass drawn from now on is over something very dark (1), or not (0): see `DEEP_SIDE`.
pub fn set_deep(k: f32) {
    DEEP.with(|c| c.set(if k.is_finite() { k.clamp(0.0, 1.0) } else { 0.0 }));
}

/// p627: the colours of the glass under the rims drawn from now on: all over, by its left side, by its right one (none: not known).
pub fn set_over(o: Option<[[f32; 3]; 3]>) {
    OVER.with(|c| c.set(o));
}

thread_local! {
    static OVER: std::cell::Cell<Option<[[f32; 3]; 3]>> = const { std::cell::Cell::new(None) };
    /// The rims worked out last, before they take their colours, so the same corner in another colour is not worked out again.
    static BEVELS: std::cell::RefCell<Vec<(BevelShape, BevelPic)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// p627: how much of the glass's colour Apple's light takes on, measured in 588 places: next to nothing over grey and brown, and over a
/// strong blue it has 15 % less red than green. (How much richer or poorer each colour of the light is, per how far that colour of the glass
/// is from its brightness.)
const LIGHT_TAKES: f32 = 0.6;
/// p627: what Apple's dark line takes away, where it is strongest, measured in 106: this much from every colour alike, and this share of what
/// is there. (Black laid over it takes a share only: over blue it came out grey where Apple's is a deep blue.)
/// p634: of what lies beside the glass (it is outside it, see `RIM_OUT`): over 60 of 255 it leaves 16, over 107 39, over 147 62, over 222 111.
const DARK_TAKES: (f32, f32) = (0.066, 0.46);
/// (how much of it is black: the least, and 16 steps of this)
const DARK_COVER: (f32, f32) = (0.46, 0.026);

/// p627: the colours of a rim on glass that is `over`, by its left or its right side, in a few steps each (rims on glass of nearly the same
/// colour are one picture): the light's three (4 bits each), how much the dark line covers (4), and the three it is painted in (4 each).
fn rim_colours(over: [[f32; 3]; 3], right: bool) -> u32 {
    let (all, by) = (over[0], over[1 + usize::from(right)]);
    let step = |v: f32| (v.round().clamp(0.0, 15.0)) as u32;
    let y = all[0] * 0.2126 + all[1] * 0.7152 + all[2] * 0.0722;
    let light = all.map(|c| step((LIGHT_TAKES * (c - y) + 0.28) / 0.04));
    // (what covers and is painted in the glass's own colour, less what is taken away, takes both away; where little covers it, what is
    // not quite the colour it was taken for still comes out right)
    let low = by.iter().fold(1.0f32, |a, b| a.min(*b)).max(0.05);
    let cover = step((DARK_TAKES.1 + DARK_TAKES.0 / low - DARK_COVER.0) / DARK_COVER.1);
    let k = DARK_COVER.0 + DARK_COVER.1 * cover as f32;
    let paint = by.map(|c| step(((k - DARK_TAKES.1) * c - DARK_TAKES.0) / 0.02));
    let join = |c: [u32; 3]| c[0] | (c[1] << 4) | (c[2] << 8);
    join(light) | (cover << 12) | (join(paint) << 16) | (1 << 31)
}

/// p627: a rim (white light, a black line) in the colours of `rim_colours` (0: as it is).
fn colour_rim(px: &[u32], code: u32) -> Vec<u32> {
    if code == 0 {
        return px.to_vec();
    }
    let at = |n: u32| ((code >> n) & 15) as f32;
    // (red, green, blue, as the picture has them: the lowest byte is the blue)
    let light = [at(8), at(4), at(0)].map(|v| 0.72 + 0.04 * v);
    let line = RIM_SHADE * 255.0;
    let cover = (DARK_COVER.0 + DARK_COVER.1 * at(12)) / 0.85;
    let paint = [at(24), at(20), at(16)].map(|v| 0.02 * v / 0.85);
    px.iter()
        .map(|p| {
            if *p == 0 {
                return 0;
            }
            let (lit, dark) = ((p & 0xFF) as f32, (p >> 24) as f32 / line * 255.0);
            let c = [0, 1, 2].map(|n| (lit * light[n] + dark * paint[n] + 0.5).clamp(0.0, 255.0) as u32);
            c[0] | (c[1] << 8) | (c[2] << 16) | (((dark * cover + 0.5).clamp(0.0, 255.0) as u32) << 24)
        })
        .collect()
}

/// p623: the line round a button on light glass: grey, thin, all the way round, three times as strong at the sides as along the top.
fn pale_line(v: f32) -> f32 {
    0.075 + 0.145 * v.clamp(0.0, 1.0).powf(2.2)
}

/// p627: the rim's glow, `t` points into the glass from the light's line, by how squarely the edge faces the light.
fn rim_halo(t: f32, u: f32) -> f32 {
    // (p630: and gone sooner round a corner than the line is: a tenth of it is left half way round Apple's)
    let k = ((u - 0.58) / 0.36).clamp(0.0, 1.0);
    RIM_HALO.iter().map(|(k, far)| k * (-t / far).exp()).sum::<f32>() * k * k * (3.0 - 2.0 * k)
}

/// p568: the Control Center's rims as they were before 564: on while it draws, off again once it is drawn.
pub fn set_full_rims(on: bool) {
    FULL_RIMS.with(|c| c.set(on));
}

thread_local! {
    /// p625: the lit outlines drawn now have Apple's light (see `round_light`).
    static ROUND_LIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p625: `rim_lit` for a light that is laid from the top down (and from the foot up): how deep down the corner, in corner radii, and
/// how much of it is there: every 15 degrees round.
pub const LIGHT_DOWN: [(f32, f32); 7] =
    [(0.0, 1.0), (0.034, 0.670), (0.134, 0.488), (0.293, 0.338), (0.5, 0.194), (0.741, 0.102), (1.0, 0.07)];

/// p625: `draw` with the light of the lit outlines in it going round the corners as every other rim's does (`rim_lit`), however tall
/// the glass is.
pub fn round_light(draw: impl FnOnce()) {
    let was = ROUND_LIGHT.with(|c| c.replace(true));
    draw();
    ROUND_LIGHT.with(|c| c.set(was));
}

/// p568: whether rims are drawn as they were before 564 now.
/// (p595: asked by the Control Center's rim, so it can draw itself the same anywhere)
pub fn full_rims() -> bool {
    FULL_RIMS.with(|c| c.get())
}

thread_local! {
    /// p606: rims for light glass (Apple's have a much fainter dark line there): on only while a light card draws.
    static PALE_RIMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p633: the rims of Apple's panels are not those of its Control Center's buttons: a panel's light lies right on its edge, one point wide and
/// strongest on the outermost half of that (a button's is a point and a half, strongest in its middle, and glows on into the glass), and it is a
/// good deal fainter. Every kind below was measured with one ruler, straight across the edges and round the corners: the menus on seven
/// pictures (one of them dark), the dock on three, the bar and Siri's panel on seven, the results and the app switcher on five.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Edge {
    /// The dock.
    Dock,
    /// The launcher's bar and Siri's panel.
    Bar,
    /// The launcher's results, its "Show Results" and the app switcher.
    Results,
    /// Menus and lists, dark or light as their words are: a hairline of shadow goes round them outside the glass (that is what makes them crisp).
    Menu,
    /// p634: the round buttons and the "Ask Siri" box on Siri's panel: far fainter than the Control Center's buttons (ten of them on five
    /// pictures and films: 12 to 24 of 255 along the top and the foot), with a dark line at the sides that shows over something light.
    Key,
    /// p635: the buttons and boxes on a window (Siri's): a dark one, a light one. Read off Apple's: dark on nine pictures of Notes (half a point
    /// of light along the top, 49 of 255 over the button's own grey, 36 along the foot, a dark half point beside it), light on five of Siri's window.
    Tool,
    ToolLight,
}

/// What such a rim is made of. The light, as a share of full brightness on the outermost half point: along the top, the foot, round the
/// corners and at the sides; what the next two half points have of it; the dark half point at the sides; the hairline outside; and whether
/// the light is added to the glass or white painted over it (light menus). `glow`: the soft light further in, along the top and the foot,
/// where the line ends (see `GLOW_FALL`; measured on the dock in seven pictures, the same in all of them to 1 of 255).
struct EdgeOf {
    top: f32,
    foot: f32,
    corner: f32,
    side: f32,
    fall: [f32; 2],
    shade: f32,
    /// p634: the dark line down the sides where it lies just outside the glass, as the Control Center's buttons have it (the dock: the same on
    /// all of eight pictures).
    beside: f32,
    hair: f32,
    paint: bool,
    glow: (f32, f32),
}

/// p633: that glow: how far in its measure is taken, in how many points it falls to a third, and where nothing is left of it.
const GLOW_FALL: (f32, f32, f32) = (1.25, 1.8, 8.0);

const EDGES: [EdgeOf; 10] = [
    // the dock (6: over something very dark)
    EdgeOf {
        top: 0.29,
        foot: 0.31,
        corner: 0.09,
        side: 0.02,
        fall: [0.56, 0.09],
        shade: 0.0,
        beside: 0.61,
        hair: 0.0,
        paint: false,
        glow: (0.055, 0.067),
    },
    // the bar
    EdgeOf {
        top: 0.185,
        foot: 0.175,
        corner: 0.075,
        side: 0.02,
        fall: [0.50, 0.10],
        shade: 0.04,
        beside: 0.0,
        hair: 0.0,
        paint: false,
        glow: (0.0, 0.0),
    },
    // the results
    EdgeOf {
        top: 0.125,
        foot: 0.165,
        corner: 0.08,
        side: 0.0,
        fall: [0.52, 0.07],
        shade: 0.20,
        beside: 0.0,
        hair: 0.0,
        paint: false,
        glow: (0.0, 0.0),
    },
    // a light menu
    EdgeOf {
        top: 0.47,
        foot: 0.55,
        corner: 0.14,
        side: 0.16,
        fall: [0.46, 0.07],
        shade: 0.0,
        beside: 0.0,
        hair: 0.195,
        paint: true,
        glow: (0.0, 0.0),
    },
    // a dark menu
    EdgeOf {
        top: 0.23,
        foot: 0.235,
        corner: 0.165,
        side: 0.12,
        fall: [0.64, 0.08],
        shade: 0.0,
        beside: 0.0,
        hair: 0.85,
        paint: false,
        glow: (0.0, 0.0),
    },
    // the dock and the results over something very dark: no dark line would show there, so the light goes on down the sides
    EdgeOf {
        top: 0.29,
        foot: 0.31,
        corner: 0.14,
        side: 0.10,
        fall: [0.56, 0.09],
        shade: 0.0,
        beside: 0.0,
        hair: 0.0,
        paint: false,
        glow: (0.055, 0.067),
    },
    EdgeOf {
        top: 0.125,
        foot: 0.165,
        corner: 0.10,
        side: 0.08,
        fall: [0.52, 0.07],
        shade: 0.0,
        beside: 0.0,
        hair: 0.0,
        paint: false,
        glow: (0.0, 0.0),
    },
    // Siri's round buttons and its box
    EdgeOf {
        top: 0.11,
        foot: 0.12,
        corner: 0.08,
        side: 0.0,
        fall: [0.60, 0.15],
        shade: 0.38,
        beside: 0.0,
        hair: 0.0,
        paint: false,
        glow: (0.0, 0.0),
    },
    // a window's buttons and boxes, dark and light
    EdgeOf {
        top: 0.19,
        foot: 0.14,
        corner: 0.06,
        side: 0.0,
        fall: [0.50, 0.12],
        shade: 0.0,
        beside: 0.55,
        hair: 0.0,
        paint: false,
        glow: (0.0, 0.0),
    },
    EdgeOf {
        top: 0.80,
        foot: 0.60,
        corner: 0.25,
        side: 0.0,
        fall: [0.80, 0.50],
        shade: 0.0,
        beside: 0.19,
        hair: 0.08,
        paint: true,
        glow: (0.0, 0.0),
    },
];

impl EdgeOf {
    /// The light where the edge faces `ny` toward straight up (-1) or down (1).
    fn lit(&self, ny: f32) -> f32 {
        let turn = ny.abs().min(1.0).acos().to_degrees();
        // (all of it only where the edge is flat, and gone from there within a few degrees)
        let flat = (-(turn / 6.0) * (turn / 6.0)).exp();
        let k = ((turn - 50.0) / 32.0).clamp(0.0, 1.0);
        let round = self.corner + (self.side - self.corner) * k * k * (3.0 - 2.0 * k);
        round + (if ny < 0.0 { self.top } else { self.foot } - round) * flat
    }
}

thread_local! {
    /// The panel whose rim is drawn now, if it is one's (see `Edge`), and which of `EDGES` (1 on; 0: a button's).
    static EDGE: std::cell::Cell<Option<Edge>> = const { std::cell::Cell::new(None) };
    static EDGE_NOW: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How large one of Apple's points is there, in the units the panel is drawn in.
    static EDGE_PT: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// `with_edge` where one of Apple's points is `pt` of the units that are drawn in (the menu bar's lists have units of their own).
pub fn with_edge_of<T>(e: Edge, pt: f32, f: impl FnOnce() -> T) -> T {
    let was = EDGE_PT.with(|c| c.replace(pt));
    let out = with_edge(e, f);
    EDGE_PT.with(|c| c.set(was));
    out
}

/// p633: `f`, in which every rim is that of the panel `e`.
pub fn with_edge<T>(e: Edge, f: impl FnOnce() -> T) -> T {
    let was = EDGE.with(|c| c.replace(Some(e)));
    let out = f();
    EDGE.with(|c| c.set(was));
    out
}

pub fn edge() -> Option<Edge> {
    EDGE.with(|c| c.get())
}

thread_local! {
    /// p614: rims with a dark line down their sides, whatever the light does: on only while the Control Center, the menu
    /// bar's lists and its widgets draw (0 off, 1 with the light, 2 that line alone).
    static SIDE_RIMS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// p614: `f`, with that dark line down the sides of every rim drawn in it.
pub fn dark_sides<T>(f: impl FnOnce() -> T) -> T {
    with_sides(1, f)
}

thread_local! {
    /// p617: how light the glass is where that line is drawn, for a window whose words do not follow it (a desktop widget).
    static SIDE_INK: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

/// p617: `dark_sides` for glass that is `light` (0 dark - 1 light) whatever colour its words are: over a white wallpaper the line
/// is the soft one of light glass.
pub fn dark_sides_on<T>(light: f32, f: impl FnOnce() -> T) -> T {
    let was = SIDE_INK.with(|c| c.replace(Some(light)));
    let out = dark_sides(f);
    SIDE_INK.with(|c| c.set(was));
    out
}

fn with_sides<T>(mode: u8, f: impl FnOnce() -> T) -> T {
    let was = SIDE_RIMS.with(|c| c.replace(mode));
    let out = f();
    SIDE_RIMS.with(|c| c.set(was));
    out
}

thread_local! {
    /// p583: rims drawn as 582 drew them (as Apple's icons are lit): on only while the Siri window's chat cards draw.
    static ICON_RIMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p583: the Siri window's chat cards keep 582's rims: on while they draw, off again once they are drawn.
#[allow(dead_code)]
pub fn set_icon_rims(on: bool) {
    ICON_RIMS.with(|c| c.set(on));
}

/// p568: the glow's rings as they were before 564 (the Control Center's).
const GLOW_RINGS_FULL: [(f32, f32); 4] = [(1.2, 0.055), (2.4, 0.034), (3.6, 0.018), (4.8, 0.007)];

/// Where a glass rim's glow (Apple's Liquid Glass edge) is, along its edge (0 facing the light, 1 the far side). p616: none
/// of it down the sides any more (0.3 before).
const GLOW_ENDS: [(f32, f32); 6] = [(0.0, 1.0), (0.22, 0.3), (0.38, 0.0), (0.62, 0.0), (0.78, 0.25), (1.0, 0.75)];

impl<'a> Painter<'a> {
    /// p622: where a point of the drawing is in the window (pixels).
    pub fn in_window(&self, x: f32, y: f32) -> (f32, f32) {
        let m = self.local * self.base;
        (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
    }

    /// The dock's rim glow (Settings -> "Glass: rim glow"), as its rim: along the top and the foot (p616: its sides are dark).
    pub fn glass_glow(&self, r: Rect, radius: f32) {
        round_light(|| raw(|| self.rim_glow(r, radius, &GLOW_ENDS, true, Some((r.cx(), r.cy() - 10_000.0)), 1.0)));
    }

    /// A rim's glow into its glass: rings just inside the edge, each lit where the rim is (`light`: along the edge, 0 - 1;
    /// `corners` / `from` as the rim's own light), `k` how strong. Once per rim and picture, only with the setting on.
    fn rim_glow(&self, r: Rect, radius: f32, light: &[(f32, f32)], corners: bool, from: Option<(f32, f32)>, k: f32) {
        if !RIM_GLOW.load(std::sync::atomic::Ordering::Relaxed) || self.alpha <= 0.002 || r.w.min(r.h) < 10.0 {
            return;
        }
        let m = self.local * self.base;
        let d = [r.x * m.M11 + m.M31, r.y * m.M22 + m.M32, r.right() * m.M11 + m.M31, r.bottom() * m.M22 + m.M32];
        let who = &*self.res as *const Res as usize;
        let frame = self.res.frame;
        let first = GLOWN.with(|g| {
            let mut g = g.borrow_mut();
            if g.0 != who || g.1 != frame {
                *g = (who, frame, Vec::new());
            }
            if g.2.iter().any(|e| (0..4).all(|i| (e[i] - d[i]).abs() < 3.5)) {
                return false;
            }
            g.2.push(d);
            true
        });
        if !first {
            return;
        }
        let glow_k = f32::from_bits(RIM_GLOW_K.load(std::sync::atomic::Ordering::Relaxed));
        if glow_k <= 0.001 {
            return;
        }
        // (p568: the Control Center's glow as it was before 564)
        let rings = if full_rims() { GLOW_RINGS_FULL } else { GLOW_RINGS };
        for (inset, a) in rings {
            if r.w.min(r.h) < 2.0 * inset + 4.0 {
                break;
            }
            let mut stops = [(0.0f32, Color::white(0.0)); 8];
            let n = light.len().min(8);
            for (s, (t, w)) in stops.iter_mut().zip(light) {
                *s = (*t, Color::white((a * k * w * glow_k).min(1.0)));
            }
            self.stroke_lit_raw(r.inset(inset), (radius - inset).max(0.0), 1.4, &stops[..n], corners, from);
        }
    }
}

impl<'a> Painter<'a> {
    /// Draw the glass rim: one picture, one call, pixel for pixel.
    pub fn draw_rim(&self, r: &RimPic, opacity: f32) {
        self.draw_rim_to(r, r.rect, opacity);
    }

    /// The same, drawn into `dst` (a picture made for an earlier size is stretched to the size the
    /// notch has now, so no gap shows at its edges).
    pub fn draw_rim_to(&self, r: &RimPic, dst: Rect, opacity: f32) {
        let a = opacity * self.alpha;
        if a <= 0.002 {
            return;
        }
        let Ok(b) = r.bmp.cast::<ID2D1Bitmap>() else { return };
        unsafe {
            let mode =
                if r.step > 1 { D2D1_INTERPOLATION_MODE_LINEAR } else { D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR };
            // only the part that holds the rim (the picture may be a little bigger)
            let src = D2D_RECT_F { left: 0.0, top: 0.0, right: r.used.0 as f32, bottom: r.used.1 as f32 };
            self.dc.DrawBitmap(&b, Some(&rf(dst)), a, mode, Some(&src), None);
        }
    }

    /// Draws premultiplied BGRA pixels (`w` x `h`) over `dst` (logical units) at `opacity`, smoothly. For small
    /// pictures worked out on the processor each frame: the bitmap comes from a pool and is only refilled.
    pub fn draw_pixels(&self, dst: Rect, w: usize, h: usize, px: &[u32], opacity: f32) {
        if let Some(pic) = self.res.rim_pic(0, 0, w, h, 2, px, 1.0) {
            self.draw_rim_to(&pic, dst, opacity);
        }
    }

    /// p606: the rim of a piece of light glass, lit from straight above (see `glass_rim`).
    pub fn pale_rim(&self, r: Rect, radius: f32) {
        PALE_RIMS.with(|c| c.set(true));
        self.glass_rim(r, radius, 1.0, (0.0, -1.0));
        PALE_RIMS.with(|c| c.set(false));
    }

    /// p633: the rim of one of Apple's panels (see `Edge`) round `r`.
    pub fn panel_rim(&self, r: Rect, radius: f32, e: Edge) {
        if self.alpha <= 0.002 || r.w < 2.0 || r.h < 2.0 {
            return;
        }
        // (`EDGES` to draw, each by its share: between dark and light words both, and the dock over something very dark)
        let deep = DEEP.with(|c| c.get());
        let two = match e {
            Edge::Bar => [(2, 1.0), (0, 0.0)],
            Edge::Key => [(8, 1.0), (0, 0.0)],
            Edge::Tool => [(9, 1.0), (0, 0.0)],
            Edge::ToolLight => [(10, 1.0), (0, 0.0)],
            Edge::Menu => [(4, ink()), (5, 1.0 - ink())],
            Edge::Dock => [(1, 1.0 - deep), (6, deep)],
            Edge::Results => [(3, 1.0 - deep), (7, deep)],
        };
        for (n, k) in two {
            if k > 0.002 {
                EDGE_NOW.with(|c| c.set(n));
                self.glass_rim_step(r, radius, self.alpha * k, -8);
                EDGE_NOW.with(|c| c.set(0));
            }
        }
    }

    /// p614: only the dark line down the sides of a rounded shape (see `dark_sides`), for the looks whose rim is drawn another
    /// way. Nothing unless `dark_sides` is on.
    pub fn side_lines(&self, r: Rect, radius: f32, k: f32) {
        if SIDE_RIMS.with(|c| c.get()) == 1 {
            let was = ink();
            if let Some(light) = SIDE_INK.with(|c| c.get()) {
                set_ink(light);
            }
            with_sides(2, || self.glass_rim(r, radius, k, (0.0, -1.0)));
            set_ink(was);
        }
    }

    /// Apple's Liquid Glass rim on a rounded shape (`r`, `radius`; smooth corners when `smooth` is on), as measured from
    /// Apple's Control Center: a line of light about one px wide at the edge, bright where it faces the light and on
    /// the far side, mostly added to what is behind so it takes on its colour; a soft glow inside it, strongest on the
    /// far side; and a faint dark line where the light does not reach, so the outline never has a gap. `dir` points toward the
    /// light, `k` is how strong. Each corner is worked out once and kept as a small picture, stretched over any size
    /// in nine pieces: a rim costs a few picture draws a frame instead of several outlines.
    pub fn glass_rim(&self, r: Rect, radius: f32, k: f32, dir: (f32, f32)) {
        let a = k.min(1.5) * self.alpha;
        if a <= 0.002 || r.w < 2.0 || r.h < 2.0 {
            return;
        }
        // (Settings -> "Glass: rim glow": the glow into the glass, lit as the rim)
        let lp = (r.cx() + dir.0 * 10_000.0, r.cy() + dir.1 * 10_000.0);
        match SIDE_RIMS.with(|c| c.get()) {
            0 => round_light(|| raw(|| self.rim_glow(r, radius, &GLOW_ENDS, true, Some(lp), k.clamp(0.5, 1.0)))),
            // p616: with dark sides the light's glow is at the top and the foot alone: down the sides it is the dark line's
            1 => round_light(|| {
                raw(|| self.rim_glow(r, radius, &GLOW_ENDS, true, Some((r.cx(), r.cy() - 10_000.0)), k.clamp(0.5, 1.0)))
            }),
            _ => {}
        }
        // (the light turns smoothly as it follows the pointer: between two of the kept directions both are drawn, each by its
        // share. It went round in 32 steps, and a straight edge lost half its light from one step to the next. At rest the light
        // stands exactly on a direction: one is drawn)
        // p609: light glass (over something light) has the light glass's rim, as an alert's card
        let k = if PALE_RIMS.with(|c| c.get()) { 0.0 } else { ink() };
        if k > 0.0 {
            PALE_RIMS.with(|c| c.set(true));
            self.glass_rim_lit(r, radius, a * k, dir);
            PALE_RIMS.with(|c| c.set(false));
        }
        if k < 1.0 {
            // p625: over something very dark its sides are a line of light, not a dark one
            let deep = if SIDE_RIMS.with(|c| c.get()) == 0 { 0.0 } else { DEEP.with(|c| c.get()) };
            if deep > 0.0 {
                DEEP_RIMS.with(|c| c.set(true));
                self.glass_rim_lit(r, radius, a * (1.0 - k) * deep, dir);
                DEEP_RIMS.with(|c| c.set(false));
            }
            if deep < 1.0 {
                self.glass_rim_lit(r, radius, a * (1.0 - k) * (1.0 - deep), dir);
            }
        }
    }

    fn glass_rim_lit(&self, r: Rect, radius: f32, a: f32, dir: (f32, f32)) {
        let turn = dir.1.atan2(dir.0) / std::f32::consts::TAU * 32.0;
        let (s0, t) = (turn.floor(), turn - turn.floor());
        if t < 0.97 {
            self.glass_rim_step(r, radius, if t > 0.03 { a * (1.0 - t) } else { a }, s0 as i32);
        }
        if t > 0.03 {
            self.glass_rim_step(r, radius, if t < 0.97 { a * t } else { a }, s0 as i32 + 1);
        }
    }

    /// `glass_rim` with the light from one of its 32 kept directions, `a` strong.
    fn glass_rim_step(&self, r: Rect, radius: f32, a: f32, step: i32) {
        let sc = self.scale.max(0.5);
        let budget = r.w.min(r.h) * 0.5;
        let rad = radius.min(budget).max(0.0);
        // (kept by the corner's size in whole device px, its smoothing in eighths, the glow's width, the light's
        // direction in 32 steps and the screen's scale: a shape that changes size as it moves reuses a few pictures, not a new one a frame)
        // p593: the corner exactly as the glass under it is drawn: its radius to a quarter px (not a whole one) and
        // its smoothing in twentieths, so the light lies on the glass's edge all the way round the corner
        let rad_px = (rad * sc * 4.0).round() / 4.0;
        let sm = if self.smooth && rad > 0.01 {
            ((budget / rad - 1.0).clamp(0.0, self.smoothing.clamp(0.0, 1.0)) * 20.0).round() / 20.0
        } else {
            0.0
        };
        let reach_px = ((1.0 + sm) * rad_px).min((budget * sc).ceil());
        // p627: a pill: its long sides ease into its round ends (see `pill_edge`): so much smoother is it along them, and so far does it reach
        let long = r.w.max(r.h) * 0.5;
        let ease = if self.smooth && rad > 0.01 {
            let most = long_smoothing(self.smoothing.clamp(0.0, 1.0), budget / rad - 1.0);
            ((long / rad - 1.0).clamp(0.0, most) * 20.0).round() / 20.0
        } else {
            0.0
        };
        let (wide, tall) = if r.w > r.h { (ease, sm) } else { (sm, ease) };
        let far_px = ((1.0 + ease) * rad_px).min((long * sc).ceil()).max(reach_px);
        // p583: a circle keeps its rim as it was; on every other shape the light fades out sooner round the corners
        let round = (r.w - r.h).abs() * sc < 1.0 && reach_px >= budget * sc - 1.0;
        let edge_now = EDGE_NOW.with(|c| c.get());
        // (how many pixels a point is: that of the line's width)
        let pt = if edge_now > 0 { sc * EDGE_PT.with(|c| c.get()) } else { sc };
        let icon = ICON_RIMS.with(|c| c.get()) && edge_now == 0;
        // (p564: a narrower glow inside the rim; p568: the Control Center's as it was before)
        let full = full_rims();
        // (p627: room for all of the glow, on every glass)
        let band_px = if full || !icon {
            ((0.2 * rad + 1.5).clamp(3.0, 8.5).min(budget * 0.8).max(1.0) * sc * 2.0).round() / 2.0
        } else {
            ((0.1 * rad + 1.0).clamp(1.5, 4.0).min(budget * 0.8).max(1.0) * sc * 2.0).round() / 2.0
        };
        let q = |v: f32| (v * 4.0).round().max(0.0) as u32;
        let ang = step as f32 / 32.0 * std::f32::consts::TAU;
        let key = (
            q(rad_px),
            q(reach_px),
            // (the smoothing along the top and down the sides, and how much further the longer one reaches)
            (wide * 20.0).round() as u32 + 32 * (tall * 20.0).round() as u32 + 1024 * q(far_px - reach_px),
            q(band_px),
            step.rem_euclid(32) as u32
                + 32 * (pt * 8.0).round() as u32
                + if full { 1 << 20 } else { 0 }
                + if round { 1 << 21 } else { 0 }
                + if icon { 1 << 22 } else { 0 }
                + ((edge_now as u32) << 16)
                + if PALE_RIMS.with(|c| c.get()) { 1 << 27 } else { 0 }
                + if DEEP_RIMS.with(|c| c.get()) { 1 << 30 } else { 0 }
                + ((SIDE_RIMS.with(|c| c.get()) as u32) << 28),
        );
        // p593: the rim lies exactly on the glass's edge wherever that falls: each corner's picture is worked out for
        // where its two edges fall between device pixels (to a quarter px) and drawn on whole pixels, crisp, never
        // smeared, so the light and the glass meet at every corner with no step or bite (it was drawn half a pixel off
        // the glass wherever the glass did not start on a whole pixel)
        let m = self.local * self.base;
        let exact = (m.M11 - sc).abs() < 1e-3 && (m.M22 - sc).abs() < 1e-3 && m.M12.abs() < 1e-6 && m.M21.abs() < 1e-6;
        // p609: the line is one pixel wide now, so it lies on whole pixels (between two it was spread over both, half as
        // strong on each); the glass at rest is put on whole pixels too
        let qq = |v: f32| v.round();
        let (dx0, dx1) = (qq(r.x * m.M11 + m.M31), qq(r.right() * m.M11 + m.M31));
        let (dy0, dy1) = (qq(r.y * m.M22 + m.M32), qq(r.bottom() * m.M22 + m.M32));
        let (gx0, gx1, gy0, gy1) = (dx0.floor(), dx1.ceil(), dy0.floor(), dy1.ceil());
        // how far in from the picture's pixels each edge lies: left, right, top, bottom
        let ph = if exact { [dx0 - gx0, gx1 - dx1, dy0 - gy0, gy1 - dy1] } else { [0.0; 4] };
        let frame = self.res.frame;
        let mut pics: Vec<(ID2D1Bitmap, usize, usize, usize)> = Vec::with_capacity(4);
        let mut cache = self.res.bevels.borrow_mut();
        // (p627: only the plain rims take the colour of the glass)
        let plain = !(icon || edge_now > 0 || PALE_RIMS.with(|c| c.get()));
        let over = OVER.with(|c| c.get()).filter(|_| plain);
        for (n, (fx, fy)) in [(ph[0], ph[2]), (ph[1], ph[2]), (ph[0], ph[3]), (ph[1], ph[3])].into_iter().enumerate() {
            let colours = over.map_or(0, |o| rim_colours(o, n % 2 == 1));
            let (f4x, f4y) = (((fx * 4.0).round() as u32).min(3), ((fy * 4.0).round() as u32).min(3));
            let shape = (key.0, key.1, key.2, key.3, key.4 + (f4x << 23) + (f4y << 25));
            let key = (shape, colours);
            if !cache.contains_key(&key) {
                let work = || {
                    let u = |v: u32| v as f32 / 4.0;
                    let (rad, p, band, at) = (u(shape.0), u(shape.1), u(shape.3), (ang.cos(), ang.sin()));
                    let (wide, tall) = ((shape.2 % 32) as f32 / 20.0, (shape.2 / 32 % 32) as f32 / 20.0);
                    if icon {
                        return bevel_pixels_icon(rad, p, wide.min(tall), band, sc, at.0, at.1, round, u(f4x), u(f4y));
                    }
                    let far = p + u(shape.2 / 1024);
                    let reach = if wide > tall { (far, p) } else { (p, far) };
                    bevel_of(rad, reach, (wide, tall), band, pt, at.0, at.1, round, u(f4x), u(f4y))
                };
                let made = BEVELS.with(|b| {
                    let mut b = b.borrow_mut();
                    if let Some(i) = b.iter().position(|e| e.0 == shape) {
                        let e = b.remove(i);
                        b.push(e);
                    } else {
                        // (p628: every window's rims come from here now, and eight were too few: a colour that changed behind the
                        // Control Center had all of them worked out again. As many as fit in 2.5 MB, the ones used last)
                        let made = std::rc::Rc::new(work());
                        let mut room = 640_000usize.saturating_sub(made.3.len());
                        let kept = b.iter().rev().take_while(|e| {
                            let fits = e.1 .3.len() <= room;
                            room = room.saturating_sub(e.1 .3.len());
                            fits
                        });
                        let gone = b.len() - kept.count();
                        b.drain(..gone);
                        b.push((shape, made));
                    }
                    b.last().map(|e| e.1.clone())
                });
                let Some(made) = made else { return };
                let (n, c, o) = (made.0, made.1, made.2);
                let px = colour_rim(&made.3, colours);
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: ManuallyDrop::new(None),
                };
                let made = unsafe {
                    self.dc.CreateBitmap(
                        D2D_SIZE_U { width: n as u32, height: n as u32 },
                        Some(px.as_ptr() as *const std::ffi::c_void),
                        (n * 4) as u32,
                        &props,
                    )
                };
                let Ok(bmp) = made else { return };
                // (at most 96 kept, four corners' worth for a few dozen shapes: the one unused longest goes)
                // (p627: one in a colour no button has had for a second goes at once: what is behind the glass has changed)
                if colours != 0 {
                    cache.retain(|k, v| k.1 == 0 || frame.saturating_sub(v.4) < 60);
                }
                if cache.len() >= 96 {
                    if let Some(old) = cache.iter().min_by_key(|(_, v)| v.4).map(|(k, _)| *k) {
                        cache.remove(&old);
                    }
                }
                cache.insert(key, (bmp, n, c, o, frame));
            }
            let Some(e) = cache.get_mut(&key) else { return };
            e.4 = frame;
            let Ok(b) = e.0.cast::<ID2D1Bitmap>() else { return };
            pics.push((b, e.1, e.2, e.3));
        }
        drop(cache);
        let (n, c, o) = (pics[0].1 as f32, pics[0].2 as f32, pics[0].3 as f32);
        // the corners as they are, the middle row and column stretched; the pieces meet on whole device pixels
        let (snx, sny): (Box<dyn Fn(f32) -> f32>, Box<dyn Fn(f32) -> f32>) = if exact {
            (
                Box::new(move |v: f32| ((v * m.M11 + m.M31).round() - m.M31) / m.M11),
                Box::new(move |v: f32| ((v * m.M22 + m.M32).round() - m.M32) / m.M22),
            )
        } else {
            (Box::new(move |v: f32| (v * sc).round() / sc), Box::new(move |v: f32| (v * sc).round() / sc))
        };
        // (the picture reaches a little outside the shape, so the edge's line is smooth there)
        let r = if exact {
            let x0 = (gx0 - o - m.M31) / m.M11;
            let y0 = (gy0 - o - m.M32) / m.M22;
            Rect::new(x0, y0, (gx1 + o - m.M31) / m.M11 - x0, (gy1 + o - m.M32) / m.M22 - y0)
        } else {
            // p576: the whole picture on whole device pixels too (half a pixel off, each corner was smeared across two
            // pixels and the stretched edges did not meet it: the light caught oddly at the corners)
            let ol = o / sc;
            let r = Rect::new(r.x - ol, r.y - ol, r.w + 2.0 * ol, r.h + 2.0 * ol);
            let (x0, y0) = (snx(r.x), sny(r.y));
            Rect::new(x0, y0, snx(r.right()) - x0, sny(r.bottom()) - y0)
        };
        let cl = c / sc;
        let xl = snx(r.x + cl.min(r.w * 0.5));
        let xr = snx(r.right() - cl.min(r.w * 0.5)).max(xl);
        let yt = sny(r.y + cl.min(r.h * 0.5));
        let yb = sny(r.bottom() - cl.min(r.h * 0.5)).max(yt);
        let lw = ((xl - r.x) * sc).clamp(0.0, n);
        let rw = ((r.right() - xr) * sc).clamp(0.0, n);
        let th = ((yt - r.y) * sc).clamp(0.0, n);
        let bh = ((r.bottom() - yb) * sc).clamp(0.0, n);
        let piece = |b: &ID2D1Bitmap, d: [f32; 4], s: [f32; 4]| {
            if d[2] - d[0] > 0.01 && d[3] - d[1] > 0.01 && s[2] > s[0] && s[3] > s[1] {
                let dst = D2D_RECT_F { left: d[0], top: d[1], right: d[2], bottom: d[3] };
                let src = D2D_RECT_F { left: s[0], top: s[1], right: s[2], bottom: s[3] };
                // p576: a one-pixel strip stretched along an edge is copied as it is (smoothed, it took in the colour of
                // the corner pixels next to it, and the edge's light ran into the corners)
                let thin = s[2] - s[0] <= 1.0 || s[3] - s[1] <= 1.0;
                let mode = if thin { D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR } else { D2D1_INTERPOLATION_MODE_LINEAR };
                unsafe {
                    self.dc.DrawBitmap(b, Some(&dst), a, mode, Some(&src), None);
                }
            }
        };
        let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
        piece(&pics[0].0, [x0, y0, xl, yt], [0.0, 0.0, lw, th]);
        piece(&pics[1].0, [xr, y0, x1, yt], [n - rw, 0.0, n, th]);
        piece(&pics[2].0, [x0, yb, xl, y1], [0.0, n - bh, lw, n]);
        piece(&pics[3].0, [xr, yb, x1, y1], [n - rw, n - bh, n, n]);
        // p594: each edge from three of its middle columns (or rows), all the same (the picture reaches two px past
        // the corner's curve), smoothed as the corners are: so the edge and the corners come out of the same filter and
        // meet with no step in their light whether or not the glass lies on whole pixels (from one column, copied
        // as it was, the edge kept its light at full strength where a corner drawn between pixels lost some)
        piece(&pics[0].0, [xl, y0, xr, yt], [c - 1.0, 0.0, c + 2.0, th]);
        piece(&pics[2].0, [xl, yb, xr, y1], [c - 1.0, n - bh, c + 2.0, n]);
        piece(&pics[0].0, [x0, yt, xl, yb], [0.0, c - 1.0, lw, c + 2.0]);
        piece(&pics[1].0, [xr, yt, x1, yb], [n - rw, c - 1.0, n, c + 2.0]);
    }

    /// p565: a round lens of clear glass over what is already drawn in the window, centred at (`cx`, `cy`), `rad` its
    /// radius: what lies under it is bent as a dome of glass bends it (a little larger in the middle, drawn in toward
    /// the middle and turned round at the rim), from the window's own picture, so it bends whatever scrolls under it.
    /// `k` is how strong (0 - 1). The clips in force are lifted for that moment and put back as they were. False if
    /// the window's picture could not be read (nothing is changed then).
    pub fn lens_under(&mut self, cx: f32, cy: f32, rad: f32, k: f32) -> bool {
        if k <= 0.01 || rad < 3.0 || self.alpha <= 0.01 {
            return false;
        }
        let held: Vec<ClipRec> = std::mem::take(&mut *self.clips.borrow_mut());
        unsafe {
            for c in held.iter().rev() {
                match c {
                    ClipRec::Rect(..) => self.dc.PopAxisAlignedClip(),
                    ClipRec::Layer(..) | ClipRec::Fade(..) => self.dc.PopLayer(),
                }
            }
        }
        let ok = self.lens_draw(cx, cy, rad, k);
        let now = self.local * self.base;
        unsafe {
            for c in &held {
                match c {
                    ClipRec::Rect(r, t) => {
                        self.dc.SetTransform(t);
                        self.dc.PushAxisAlignedClip(r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    ClipRec::Layer(g, b, t) => {
                        self.dc.SetTransform(t);
                        self.push_layer(g, *b);
                    }
                    ClipRec::Fade(r, top, bot, sideways, t) => {
                        self.dc.SetTransform(t);
                        if !self.fade_layer(*r, *top, *bot, *sideways) {
                            // (something has to be there to pop: a plain edge)
                            if let Some(g) = self.path(|b| b.rounded_rect(*r, 0.0, true)) {
                                self.push_layer(&g, rf(*r));
                            }
                        }
                    }
                }
            }
            self.dc.SetTransform(&now);
        }
        *self.clips.borrow_mut() = held;
        ok
    }

    /// The lens itself (no clip in force).
    fn lens_draw(&mut self, cx: f32, cy: f32, rad: f32, k: f32) -> bool {
        let m = self.local * self.base;
        let sc = m.M11.abs().max(0.1);
        unsafe {
            let Ok(target) = self.dc.GetTarget() else { return false };
            let Ok(tb) = target.cast::<ID2D1Bitmap1>() else { return false };
            let size = tb.GetPixelSize();
            let (dcx, dcy, dr) = (cx * m.M11 + m.M31, cy * m.M22 + m.M32, rad * sc);
            let x0 = (dcx - dr - 2.0).floor().max(0.0) as u32;
            let y0 = (dcy - dr - 2.0).floor().max(0.0) as u32;
            let x1 = ((dcx + dr + 2.0).ceil().max(0.0) as u32).min(size.width);
            let y1 = ((dcy + dr + 2.0).ceil().max(0.0) as u32).min(size.height);
            if x1 <= x0 + 4 || y1 <= y0 + 4 {
                return false;
            }
            let (w, h) = (x1 - x0, y1 - y0);
            // (the spare picture is shared with `frost_under`: each puts what was drawn before it on the window first)
            if !self.res.frost.as_ref().is_some_and(|f| f.0 >= w && f.1 >= h) {
                let (cw, ch) = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
                let Ok(b) = self.dc.CreateBitmap(D2D_SIZE_U { width: cw, height: ch }, None, 0, &lens_props()) else {
                    return false;
                };
                self.res.frost = Some((cw, ch, b));
            }
            let Some((_, _, spare)) = self.res.frost.clone() else { return false };
            if !self.res.lens_fx.as_ref().is_some_and(|(d, _)| *d == self.dc) {
                let Ok(fx) = self.dc.CreateEffect(&CLSID_D2D1DisplacementMap) else { return false };
                // (sideways from the red, up and down from the green)
                let _ = fx.SetValue(1, D2D1_PROPERTY_TYPE_ENUM, &0u32.to_le_bytes());
                let _ = fx.SetValue(2, D2D1_PROPERTY_TYPE_ENUM, &1u32.to_le_bytes());
                self.res.lens_fx = Some((self.dc.clone(), fx));
                self.res.lens_maps.clear();
            }
            let Some((_, fx)) = self.res.lens_fx.clone() else { return false };
            let q = |v: f32| (v * 4.0).round().max(0.0) as u32;
            let (ox, oy) = (dcx - x0 as f32, dcy - y0 as f32);
            let key = (w, h, q(ox), q(oy), q(dr));
            let map = match self.res.lens_maps.iter().find(|e| e.0 == key) {
                Some(e) => e.1.clone(),
                None => {
                    let px = lens_map(w, h, key.2 as f32 / 4.0, key.3 as f32 / 4.0, key.4 as f32 / 4.0);
                    let Ok(b) = self.dc.CreateBitmap(
                        D2D_SIZE_U { width: w, height: h },
                        Some(px.as_ptr() as *const _),
                        w * 4,
                        &lens_props(),
                    ) else {
                        return false;
                    };
                    if self.res.lens_maps.len() >= 12 {
                        self.res.lens_maps.clear();
                    }
                    self.res.lens_maps.push((key, b.clone()));
                    b
                }
            };
            // what has been drawn so far, from the window into the spare picture
            if self.dc.Flush(None, None).is_err() {
                return false;
            }
            let src = D2D_RECT_U { left: x0, top: y0, right: x1, bottom: y1 };
            if spare.CopyFromBitmap(Some(&D2D_POINT_2U { x: 0, y: 0 }), &tb, Some(&src)).is_err() {
                return false;
            }
            let _ = fx.SetValue(0, D2D1_PROPERTY_TYPE_FLOAT, &(2.0 * LENS_MOST * dr * k.min(1.0)).to_le_bytes());
            fx.SetInput(0, &spare, true);
            fx.SetInput(1, &map, true);
            let Ok(out) = fx.GetOutput() else { return false };
            let ibp = D2D1_IMAGE_BRUSH_PROPERTIES {
                sourceRectangle: D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 },
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let bp = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2::translation(x0 as f32, y0 as f32) };
            let Ok(brush) = self.dc.CreateImageBrush(&out, &ibp, Some(&bp)) else { return false };
            let Some(g) = self.path(|pb| pb.rounded_rect(Rect::new(dcx - dr, dcy - dr, 2.0 * dr, 2.0 * dr), dr, true))
            else {
                return false;
            };
            // the bent picture takes the place of what was there (inside the lens only)
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.dc.FillGeometry(&g, &brush, None);
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            self.dc.SetTransform(&m);
        }
        true
    }

    /// p622: draws what `draw` draws in `area` into a picture of its own, once for each `key`, for `show_kept` to show: a long list
    /// that scrolls is then one picture that moves. Only while no clip is open. False (and nothing is kept) when the picture would
    /// be too large or the graphics card says no.
    pub fn keep(&mut self, key: u64, area: Rect, draw: impl FnOnce(&mut Self)) -> bool {
        if self.res.kept.as_ref().is_some_and(|k| k.0 == key) {
            return true;
        }
        let was = self.res.kept.take();
        let (w, h) = ((area.w * self.scale).ceil().max(1.0) as u32, (area.h * self.scale).ceil().max(1.0) as u32);
        // (48 MB, about 380 apps at 150 %)
        if !self.clips.borrow().is_empty() || h > 16_000 || w as u64 * h as u64 * 4 > 48 << 20 {
            return false;
        }
        unsafe {
            let Ok(prev) = self.dc.GetTarget() else { return false };
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            // (one of the same size is drawn over)
            let bmp = match was.filter(|k| (k.1, k.2) == (w, h)) {
                Some(k) => k.3,
                None => match self.dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props) {
                    Ok(b) => b,
                    Err(_) => return false,
                },
            };
            let (base, local, alpha) = (self.base, self.local, self.alpha);
            self.dc.SetTarget(&bmp);
            self.base = Matrix3x2 {
                M11: self.scale,
                M12: 0.0,
                M21: 0.0,
                M22: self.scale,
                M31: (-area.x * self.scale).round(),
                M32: (-area.y * self.scale).round(),
            };
            self.local = Matrix3x2::identity();
            self.alpha = 1.0;
            self.dc.SetTransform(&self.base);
            self.dc.Clear(None);
            draw(self);
            (self.base, self.local, self.alpha) = (base, local, alpha);
            self.dc.SetTarget(&prev);
            let m = self.local * self.base;
            self.dc.SetTransform(&m);
            self.res.kept = Some((key, w, h, bmp));
        }
        true
    }

    /// p622: the picture kept for `key`, its upper left corner at `x`, `y`, as much of it as shows in `view`. False when there is none.
    pub fn show_kept(&mut self, key: u64, x: f32, y: f32, view: Rect) -> bool {
        let Some((_, w, h, bmp)) = self.res.kept.as_ref().filter(|k| k.0 == key && key != 0) else { return false };
        let sc = self.scale;
        // (pixel for pixel: whole rows of it, and it lies on whole pixels)
        let from = ((view.y - y) * sc).floor().clamp(0.0, *h as f32);
        let to = ((view.bottom() - y) * sc).ceil().clamp(from, *h as f32);
        if to - from < 1.0 {
            return true;
        }
        let src = D2D_RECT_F { left: 0.0, top: from, right: *w as f32, bottom: to };
        let m = self.local * self.base;
        let whole = (m.M11 - sc).abs() < 1e-4 && (m.M22 - sc).abs() < 1e-4;
        unsafe {
            if whole {
                let (px, py) = ((x * sc + m.M31).round(), (y * sc + m.M32).round());
                let d = D2D_RECT_F { left: px, top: py + from, right: px + *w as f32, bottom: py + to };
                self.dc.SetTransform(&Matrix3x2::identity());
                self.dc.DrawBitmap(
                    bmp,
                    Some(&d),
                    self.alpha,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&src),
                    None,
                );
                self.dc.SetTransform(&m);
            } else {
                let d = D2D_RECT_F { left: x, top: y + from / sc, right: x + *w as f32 / sc, bottom: y + to / sc };
                self.dc.DrawBitmap(bmp, Some(&d), self.alpha, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
            }
        }
        true
    }

    /// p622: the kept picture is let go.
    pub fn drop_kept(&mut self) {
        self.res.kept = None;
    }

    /// p567: a section drawn aside: what is drawn from here to `end_soft` is kept, to be drawn there out of focus (as
    /// Apple's windows are for the first and last frames of opening and closing). Only while something moves (a few
    /// frames): at rest nothing of this runs. None (and nothing changes) while a clip is open or the graphics card says
    /// no; then it is all drawn sharp, as before.
    pub fn begin_soft(&mut self) -> Option<Soft> {
        if !self.clips.borrow().is_empty() {
            return None;
        }
        unsafe {
            let prev = self.dc.GetTarget().ok()?;
            let list = self.dc.CreateCommandList().ok()?;
            self.dc.SetTarget(&list);
            Some(Soft { prev, list })
        }
    }

    /// p567: draws what was set aside since `begin_soft`, blurred by `sigma` (logical px; sharp at 0).
    pub fn end_soft(&mut self, s: Soft, sigma: f32) {
        unsafe {
            self.dc.SetTarget(&s.prev);
            if s.list.Close().is_err() {
                let m = self.local * self.base;
                self.dc.SetTransform(&m);
                return;
            }
            self.dc.SetTransform(&Matrix3x2::identity());
            let px = sigma * self.scale;
            let mut done = false;
            if px > 0.3 {
                if let Ok(fx) = self.dc.CreateEffect(&CLSID_D2D1GaussianBlur) {
                    let _ = fx.SetValue(0, D2D1_PROPERTY_TYPE_FLOAT, &px.to_le_bytes());
                    fx.SetInput(0, &s.list, true);
                    if let Ok(out) = fx.GetOutput() {
                        self.dc.DrawImage(
                            &out,
                            None,
                            None,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            D2D1_COMPOSITE_MODE_SOURCE_OVER,
                        );
                        done = true;
                    }
                }
            }
            if !done {
                self.dc.DrawImage(&s.list, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            }
            let m = self.local * self.base;
            self.dc.SetTransform(&m);
        }
    }

    /// Blurs what has been drawn so far inside the rounded shape `r` (logical units) by `sigma` (logical px), in
    /// place: a glass button over the window's own content (a list scrolling under it) shows it softened, as Apple's
    /// Liquid Glass does, instead of sharp. Only where no clip layer is open (an axis-aligned clip is fine). False
    /// when it could not be done (nothing is changed then).
    pub fn frost_under(&mut self, r: Rect, radius: f32, sigma: f32) -> bool {
        let m = self.local * self.base;
        let sc = m.M11.abs().max(0.1);
        unsafe {
            let Ok(target) = self.dc.GetTarget() else { return false };
            let Ok(tb) = target.cast::<ID2D1Bitmap1>() else { return false };
            let size = tb.GetPixelSize();
            let (dx, dy, dw, dh) = (r.x * m.M11 + m.M31, r.y * m.M22 + m.M32, r.w * m.M11, r.h * m.M22);
            let pad = sigma * sc * 3.5 + 2.0;
            let x0 = (dx - pad).floor().max(0.0) as u32;
            let y0 = (dy - pad).floor().max(0.0) as u32;
            let x1 = ((dx + dw + pad).ceil().max(0.0) as u32).min(size.width);
            let y1 = ((dy + dh + pad).ceil().max(0.0) as u32).min(size.height);
            if x1 <= x0 + 2 || y1 <= y0 + 2 {
                return false;
            }
            let (w, h) = (x1 - x0, y1 - y0);
            if !self.res.frost.as_ref().is_some_and(|f| f.0 >= w && f.1 >= h) {
                let (cw, ch) = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: ManuallyDrop::new(None),
                };
                let Ok(b) = self.dc.CreateBitmap(D2D_SIZE_U { width: cw, height: ch }, None, 0, &props) else {
                    return false;
                };
                self.res.frost = Some((cw, ch, b));
            }
            let Some((_, _, spare)) = self.res.frost.clone() else { return false };
            // (the blur belongs to the drawing it was made on)
            if !self.res.frost_fx.as_ref().is_some_and(|(d, _)| *d == self.dc) {
                let Ok(fx) = self.dc.CreateEffect(&CLSID_D2D1GaussianBlur) else { return false };
                // (border: hard, so the piece's own edges do not fade)
                let _ = fx.SetValue(2, D2D1_PROPERTY_TYPE_ENUM, &1u32.to_le_bytes());
                self.res.frost_fx = Some((self.dc.clone(), fx));
            }
            let Some((_, fx)) = self.res.frost_fx.clone() else { return false };
            // what has been drawn so far, from the window into the spare picture
            if self.dc.Flush(None, None).is_err() {
                return false;
            }
            let src = D2D_RECT_U { left: x0, top: y0, right: x1, bottom: y1 };
            if spare.CopyFromBitmap(Some(&D2D_POINT_2U { x: 0, y: 0 }), &tb, Some(&src)).is_err() {
                return false;
            }
            let _ = fx.SetValue(0, D2D1_PROPERTY_TYPE_FLOAT, &(sigma * sc).to_le_bytes());
            fx.SetInput(0, &spare, true);
            let Ok(out) = fx.GetOutput() else { return false };
            let ibp = D2D1_IMAGE_BRUSH_PROPERTIES {
                sourceRectangle: D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 },
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let bp = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2::translation(x0 as f32, y0 as f32) };
            let Ok(brush) = self.dc.CreateImageBrush(&out, &ibp, Some(&bp)) else { return false };
            let rd = Rect::new(dx, dy, dw, dh);
            let rr = radius * sc;
            let smooth = self.smooth;
            let Some(g) = self.path(|pb| {
                if smooth {
                    pb.smooth_rounded_rect(rd, rr);
                } else {
                    pb.rounded_rect(rd, rr, true);
                }
            }) else {
                return false;
            };
            // the softened picture takes the place of what was there (inside the shape only)
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.dc.FillGeometry(&g, &brush, None);
            self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            self.dc.SetTransform(&m);
        }
        true
    }

    /// Fill a rounded card with a part of a small picture, stretched smoothly by the graphics card. The picture
    /// sits where its own `rect` says (in the same units as `card`).
    pub fn fill_rim_rounded(&self, r: &RimPic, card: Rect, radius: f32, opacity: f32) {
        let a = opacity * self.alpha;
        if a <= 0.002 || card.w <= 0.5 || card.h <= 0.5 || r.used.0 == 0 {
            return;
        }
        unsafe {
            let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let Ok(brush) = self.dc.CreateBitmapBrush(&r.bmp, Some(&bprops), None) else { return };
            let k = r.rect.w / r.used.0 as f32;
            let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: r.rect.x, M32: r.rect.y };
            brush.SetTransform(&m);
            brush.SetOpacity(a);
            let rad = radius.min(card.w * 0.5).min(card.h * 0.5);
            // (with Apple's smooth corners when the painter draws them, so the blur fits the glass exactly)
            match self.path(|b| b.smooth_rounded_rect(card, rad)) {
                Some(g) => self.dc.FillGeometry(&g, &brush, None),
                None => {
                    let rr = D2D1_ROUNDED_RECT { rect: rf(card), radiusX: rad, radiusY: rad };
                    self.dc.FillRoundedRectangle(&rr, &brush);
                }
            }
        }
    }
}

impl Res {
    /// Blend the strip's pictures (sharp, then lighter to heavier blur) into ONE picture. Each
    /// layer is laid down through a smooth vertical fade, so the blur grows steadily toward the
    /// rim with no slices and no steps, and the screen then draws a single picture. Called each
    /// time the strip is redrawn; the masks and the rectangle are made once per strip height.
    /// Returns false (and clears the baked picture) when something is missing.
    pub fn bake_band(&mut self, gfx: &Gfx, s: &mut Snapshot) -> bool {
        if s.bufs.len() != 4 || s.half.is_none() || s.soft.is_none() || s.far.is_none() {
            s.baked = None;
            return false;
        }
        let ok = self.bake_band_inner(gfx, s).is_some();
        if !ok {
            s.baked = None;
        }
        ok
    }

    fn bake_band_inner(&mut self, gfx: &Gfx, s: &mut Snapshot) -> Option<()> {
        let (w, h) = s.px;
        let dc = self.dc.clone();
        let ease = |a: f32, b: f32, x: f32| {
            let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        unsafe {
            if self.band_mask.as_ref().map(|m| m.0) != Some(h) {
                const N: usize = 40;
                let mut masks = Vec::with_capacity(4);
                for l in 0..4usize {
                    let mut stops = [D2D1_GRADIENT_STOP::default(); N];
                    for (j, st) in stops.iter_mut().enumerate() {
                        let u = j as f32 / (N - 1) as f32;
                        // how much of each picture a row takes: two neighbouring ones are blended so
                        // that together they add up to exactly `fade` of coverage
                        let pos = ease(0.0, 1.0, u) * 2.5;
                        let lo = pos.floor();
                        let mix = pos - lo;
                        let fade = 1.0 - 0.72 * ease(0.25, 1.0, u);
                        let under = fade * (1.0 - mix) / (1.0 - mix * fade).max(0.05);
                        let lo = lo as usize;
                        let a = if l == lo {
                            under
                        } else if l == lo + 1 && mix > 0.01 {
                            mix * fade
                        } else {
                            0.0
                        };
                        *st = D2D1_GRADIENT_STOP { position: u, color: D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a } };
                    }
                    let coll = ID2D1RenderTarget::CreateGradientStopCollection(
                        &dc,
                        &stops,
                        D2D1_GAMMA_2_2,
                        D2D1_EXTEND_MODE_CLAMP,
                    )
                    .ok()?;
                    let props =
                        D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(0.0, 0.0), endPoint: v2(0.0, h as f32) };
                    masks.push(dc.CreateLinearGradientBrush(&props, None, &coll).ok()?);
                }
                self.band_mask = Some((h, masks));
            }
            if self.band_geo.as_ref().map(|g| g.0) != Some((w, h)) {
                let r = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
                let geo: ID2D1Geometry = gfx.d2d_factory.CreateRectangleGeometry(&r).ok()?.cast().ok()?;
                self.band_geo = Some(((w, h), geo));
            }
            if s.baked.is_none() {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    colorContext: ManuallyDrop::new(None),
                };
                let bmp = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).ok()?;
                let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
                };
                let brush = dc.CreateBitmapBrush(&bmp, Some(&bprops), None).ok()?;
                s.baked = Some((bmp, brush));
            }
            let (bmp, _) = s.baked.as_ref()?;
            let (_, masks) = self.band_mask.as_ref()?;
            let (_, geo) = self.band_geo.as_ref()?;
            let layers = [Some(&s.brush), s.half.as_ref(), s.soft.as_ref(), s.far.as_ref()];
            dc.SetTarget(bmp);
            dc.SetTransform(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 });
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            // a mask brush needs aliased drawing; a pixel-aligned rectangle has no edge to smooth
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            for (l, (layer, mask)) in layers.iter().zip(masks.iter()).enumerate() {
                let Some(b) = layer else { continue };
                let f = (1u32 << l) as f32;
                b.SetTransform(&Matrix3x2 { M11: f, M12: 0.0, M21: 0.0, M22: f, M31: 0.0, M32: 0.0 });
                b.SetOpacity(1.0);
                dc.FillGeometry(geo, *b, mask);
            }
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let ok = dc.EndDraw(None, None).is_ok();
            dc.SetTarget(None);
            ok.then_some(())
        }
    }
}

impl Snapshot {
    /// True once the blended strip picture exists.
    pub fn is_baked(&self) -> bool {
        self.baked.is_some()
    }
}

impl<'a> Painter<'a> {
    /// Draw the blended strip through `shape` (the notch outline, so the rounded corners are
    /// smooth), limited to the strip's own rectangle. One fill, whatever the strip height.
    pub fn snapshot_baked(&self, s: &Snapshot, shape: &ID2D1Geometry) -> bool {
        let Some((_, b)) = &s.baked else { return false };
        let a = self.alpha;
        if a <= 0.002 {
            return true;
        }
        let k = 1.0 / self.scale;
        let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: s.rect.x, M32: s.rect.y };
        self.push_clip(s.rect);
        unsafe {
            b.SetTransform(&m);
            b.SetOpacity(a);
            self.dc.FillGeometry(shape, b, None);
        }
        self.pop_clip();
        true
    }
}

impl Res {
    /// Draw `draw` into a new picture covering `region` (logical units). Everything is painted
    /// with the same coordinates as on screen. Returns None if the picture could not be made
    /// (the caller then simply draws live).
    pub fn render_snapshot(
        &mut self,
        gfx: &Gfx,
        scale: f32,
        region: Rect,
        key: u64,
        reuse: Option<Snapshot>,
        deep: bool,
        draw: impl FnOnce(&mut Painter),
    ) -> Option<Snapshot> {
        let x0 = (region.x * scale).floor();
        let y0 = (region.y * scale).floor();
        let x1 = ((region.x + region.w) * scale).ceil();
        let y1 = ((region.y + region.h) * scale).ceil();
        let (w, h) = ((x1 - x0).max(0.0) as u32, (y1 - y0).max(0.0) as u32);
        if w < 2 || h < 2 || w > 4096 || h > 4096 {
            return None;
        }
        let dc = self.dc.clone();
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let ident = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 };
        // one halving step: `src` averaged down into `dst`
        let down = |src: &ID2D1Bitmap1, dst: &ID2D1Bitmap1, nw: u32, nh: u32| -> bool {
            let Ok(from) = src.cast::<ID2D1Bitmap>() else { return false };
            unsafe {
                dc.SetTarget(dst);
                dc.SetTransform(&ident);
                dc.BeginDraw();
                dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                let d = D2D_RECT_F { left: 0.0, top: 0.0, right: nw as f32, bottom: nh as f32 };
                dc.DrawBitmap(&from, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                let ok = dc.EndDraw(None, None).is_ok();
                dc.SetTarget(None);
                ok
            }
        };
        unsafe {
            // the same size as last time: draw into the pictures that already exist
            if let Some(mut old) = reuse.filter(|r| r.px == (w, h) && r.bufs.len() == 4) {
                dc.SetTarget(&old.bufs[0]);
                dc.BeginDraw();
                {
                    let mut p = Painter::new(dc.clone(), gfx, &mut *self, scale, -x0, -y0);
                    p.clear();
                    draw(&mut p);
                }
                let ok = dc.EndDraw(None, None).is_ok();
                dc.SetTarget(None);
                if !ok {
                    return None;
                }
                let (mut sw, mut sh) = (w, h);
                for i in 1..4 {
                    let (nw, nh) = (sw.div_ceil(2).max(1), sh.div_ceil(2).max(1));
                    if !down(&old.bufs[i - 1], &old.bufs[i], nw, nh) {
                        return None;
                    }
                    sw = nw;
                    sh = nh;
                }
                old.rect = Rect::new(x0 / scale, y0 / scale, w as f32 / scale, h as f32 / scale);
                old.key = key;
                old.born = std::time::Instant::now();
                old.blur_used = None;
                old.mips.clear();
                return Some(old);
            }
            let bmp = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).ok()?;
            dc.SetTarget(&bmp);
            dc.BeginDraw();
            {
                let mut p = Painter::new(dc.clone(), gfx, &mut *self, scale, -x0, -y0);
                p.clear();
                draw(&mut p);
            }
            let ok = dc.EndDraw(None, None).is_ok();
            dc.SetTarget(None);
            if !ok {
                return None;
            }
            let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let brush = dc.CreateBitmapBrush(&bmp, Some(&bprops), None).ok()?;
            // Halve the picture three times (each step averages 2x2 pixels). Stretched back up with a
            // smooth filter each step reads as a blur, a stronger one the smaller it is, for a
            // fraction of a real blur's cost. A page picture only ever needs the quarter-size step
            // (`deep` keeps all three, for the bottom strip); the others are let go straight away.
            let smooth = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            };
            let mut bufs: Vec<ID2D1Bitmap1> = Vec::new();
            let mut brushes: [Option<ID2D1BitmapBrush1>; 3] = [None, None, None];
            let built = (|| -> Option<()> {
                let mut src: ID2D1Bitmap1 = bmp.clone();
                let (mut sw, mut sh) = (w, h);
                if deep {
                    bufs.push(bmp.clone());
                }
                for (i, slot) in brushes.iter_mut().enumerate() {
                    if !deep && i >= 2 {
                        break; // the eighth-size step is only used by the bottom strip
                    }
                    let (nw, nh) = (sw.div_ceil(2).max(1), sh.div_ceil(2).max(1));
                    let small = dc.CreateBitmap(D2D_SIZE_U { width: nw, height: nh }, None, 0, &props).ok()?;
                    if !down(&src, &small, nw, nh) {
                        return None;
                    }
                    if deep || i == 1 {
                        *slot = Some(dc.CreateBitmapBrush(&small, Some(&smooth), None).ok()?);
                    }
                    if deep {
                        bufs.push(small.clone());
                    }
                    src = small;
                    sw = nw;
                    sh = nh;
                }
                Some(())
            })();
            if built.is_none() {
                bufs.clear();
                brushes = [None, None, None];
            }
            let [half, soft, far] = brushes;
            Some(Snapshot {
                brush,
                soft,
                half,
                far,
                rect: Rect::new(x0 / scale, y0 / scale, w as f32 / scale, h as f32 / scale),
                key,
                born: std::time::Instant::now(),
                bufs,
                px: (w, h),
                baked: None,
                src: bmp.clone(),
                mips: Vec::new(),
                blur: None,
                blur_used: None,
            })
        }
    }
}

impl Snapshot {
    /// Let go of the blur pictures (memory) once nothing is blurring any more.
    pub fn release_blur(&mut self) {
        self.blur = None;
        self.mips.clear();
        self.blur_used = None;
    }
}

impl Res {
    /// Blur a picture by about `sigma` device pixels. It is shrunk in halves to a small size, the
    /// last step lands on an exact size (so the strength changes smoothly), and it is then stretched
    /// back up in steps of at most 2x, so the result is smooth instead of blocky. The only pictures
    /// kept are the small ones, and they are let go when the blur is over. Returns false when there
    /// is nothing to blur (the sharp picture is then drawn instead).
    pub fn blur_snapshot(&mut self, s: &mut Snapshot, sigma: f32) -> bool {
        s.blur_used = None;
        if sigma < 0.9 {
            s.release_blur();
            return false;
        }
        let (w, h) = s.px;
        let tb = self.true_blur;
        // a real blur: shrink until it is only a few pixels wide, blur there, stretch back
        let f = if tb { (sigma / 2.5).max(2.0) } else { (sigma / 0.43).clamp(2.0, 64.0) };
        let k = (f.log2().floor().max(1.0) as usize).min(if tb { 5 } else { 6 });
        let dc = self.dc.clone();
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let ident = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 };
        let clear = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        // `from` (or just its top-left `part` of pixels) drawn into `to`, stretched to nw x nh pixels
        let draw = |from: &ID2D1Bitmap1, to: &ID2D1Bitmap1, nw: u32, nh: u32, part: Option<(u32, u32)>| -> bool {
            let Ok(src) = from.cast::<ID2D1Bitmap>() else { return false };
            let part = part.map(|(a, b)| D2D_RECT_F { left: 0.0, top: 0.0, right: a as f32, bottom: b as f32 });
            unsafe {
                dc.SetTarget(to);
                dc.SetTransform(&ident);
                dc.BeginDraw();
                dc.Clear(Some(&clear));
                let d = D2D_RECT_F { left: 0.0, top: 0.0, right: nw as f32, bottom: nh as f32 };
                match &part {
                    Some(r) => {
                        dc.DrawBitmap(&src, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(r), None)
                    }
                    None => dc.DrawBitmap(&src, Some(&d), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None),
                }
                let ok = dc.EndDraw(None, None).is_ok();
                dc.SetTarget(None);
                ok
            }
        };
        let dims = |lvl: usize| (w.div_ceil(1u32 << lvl).max(1), h.div_ceil(1u32 << lvl).max(1));
        // the small pictures (made once; they are redrawn every frame)
        while s.mips.len() < k {
            let (nw, nh) = dims(s.mips.len() + 1);
            let Ok(next) = (unsafe { dc.CreateBitmap(D2D_SIZE_U { width: nw, height: nh }, None, 0, &props) }) else {
                s.release_blur();
                return false;
            };
            s.mips.push(next);
        }
        // the exact-size picture: never larger than half the original
        let (sw, sh) = (((w as f32 / f).ceil() as u32).max(2), ((h as f32 / f).ceil() as u32).max(2));
        if s.blur.is_none() {
            let (bw, bh) = dims(1);
            s.blur = unsafe { dc.CreateBitmap(D2D_SIZE_U { width: bw + 2, height: bh + 2 }, None, 0, &props) }.ok();
        }
        let Some(blur) = &s.blur else { return false };
        // shrink
        for lvl in 1..=k {
            let from = if lvl == 1 { &s.src } else { &s.mips[lvl - 2] };
            let (nw, nh) = dims(lvl);
            if !draw(from, &s.mips[lvl - 1], nw, nh, None) {
                return false;
            }
        }
        let (nw, nh) = dims(k);
        if tb {
            let taps = gauss_taps(sigma / (1u32 << k) as f32);
            let (Ok(m), Ok(bl)) = (s.mips[k - 1].cast::<ID2D1Bitmap>(), blur.cast::<ID2D1Bitmap>()) else {
                return false;
            };
            if !gauss_pass(&dc, &m, blur, nw, nh, &taps, true)
                || !gauss_pass(&dc, &bl, &s.mips[k - 1], nw, nh, &taps, false)
            {
                return false;
            }
        } else {
            if !draw(&s.mips[k - 1], blur, sw, sh, None) {
                return false;
            }
            // stretch back up, never more than 2x at a time
            if !draw(blur, &s.mips[k - 1], nw, nh, Some((sw, sh))) {
                return false;
            }
        }
        for lvl in (1..k).rev() {
            let (nw, nh) = dims(lvl);
            if !draw(&s.mips[lvl], &s.mips[lvl - 1], nw, nh, None) {
                return false;
            }
        }
        s.blur_used = Some((0, 0));
        true
    }
}

impl<'a> Painter<'a> {
    /// Draw a snapshot as prepared by `Res::blur_snapshot` (the sharp picture if it was not blurred).
    pub fn snapshot_blurred(&self, s: &Snapshot, dx: f32, dy: f32, opacity: f32) {
        let a = opacity * self.alpha;
        if a <= 0.002 {
            return;
        }
        let Some(bm) = s.blur_used.and(s.mips.first()).and_then(|m| m.cast::<ID2D1Bitmap>().ok()) else {
            self.snapshot(s, dx, dy, opacity);
            return;
        };
        let (x, y) = (s.rect.x + dx, s.rect.y + dy);
        let dest = D2D_RECT_F { left: x, top: y, right: x + s.rect.w, bottom: y + s.rect.h };
        unsafe {
            self.dc.DrawBitmap(&bm, Some(&dest), a, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }

    /// `snapshot_blurred`, drawn `sc` times its size around its middle and moved by (dx, dy).
    pub fn snapshot_blurred_scaled(&self, s: &Snapshot, sc: f32, dx: f32, dy: f32, opacity: f32) {
        let a = opacity * self.alpha;
        if a <= 0.002 || sc <= 0.01 {
            return;
        }
        let Some(bm) = s.blur_used.and(s.mips.first()).and_then(|m| m.cast::<ID2D1Bitmap>().ok()) else {
            self.snapshot_scaled(s, sc, dx, dy, opacity, false);
            return;
        };
        let (w, h) = (s.rect.w * sc, s.rect.h * sc);
        let x = s.rect.x + (s.rect.w - w) * 0.5 + dx;
        let y = s.rect.y + (s.rect.h - h) * 0.5 + dy;
        let dest = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
        unsafe {
            self.dc.DrawBitmap(&bm, Some(&dest), a, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }
}

/// Normalised Gaussian weights for a blur `sigma` pixels wide.
fn gauss_taps(sigma: f32) -> Vec<f32> {
    let sigma = sigma.max(0.3);
    let r = (sigma * 2.6).ceil().clamp(1.0, 14.0) as i32;
    let mut t: Vec<f32> = (-r..=r).map(|i| (-((i * i) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = t.iter().sum();
    t.iter_mut().for_each(|x| *x /= sum);
    t
}

/// One direction of a Gaussian blur: the top-left `w` x `h` pixels of `from` are added up into `to`
/// (cleared first) shifted by each tap's distance and scaled by its weight.
fn gauss_pass(
    dc: &ID2D1DeviceContext,
    from: &ID2D1Bitmap,
    to: &ID2D1Bitmap1,
    w: u32,
    h: u32,
    taps: &[f32],
    horiz: bool,
) -> bool {
    let r = (taps.len() / 2) as i32;
    let src = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
    let ident = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 };
    unsafe {
        dc.SetTarget(to);
        dc.SetTransform(&ident);
        dc.BeginDraw();
        dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
        for (i, &wt) in taps.iter().enumerate() {
            let d = (i as i32 - r) as f32;
            let (dx, dy) = if horiz { (d, 0.0) } else { (0.0, d) };
            let dest = D2D_RECT_F { left: dx, top: dy, right: dx + w as f32, bottom: dy + h as f32 };
            dc.DrawBitmap(from, Some(&dest), wt, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, Some(&src), None);
        }
        dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        let ok = dc.EndDraw(None, None).is_ok();
        dc.SetTarget(None);
        ok
    }
}

/// A picture the device context can draw into.
fn tb_bitmap(dc: &ID2D1DeviceContext, w: u32, h: u32) -> Option<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe { dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).ok() }
}

impl<'a> Painter<'a> {
    /// Whether blurs are real Gaussian blurs (the setting) or the quick shrink-and-stretch kind.
    pub fn true_blur(&self) -> bool {
        self.res.true_blur
    }

    /// Text blurred by `sigma` (logical px). The text is drawn small into a spare picture, blurred
    /// there with a real Gaussian and stretched back, so a big blur costs little.
    pub fn text_blurred(&mut self, s: &str, r: Rect, style: &TextStyle, sigma: f32) {
        if s.is_empty() || style.color.a * self.alpha <= 0.001 {
            return;
        }
        if sigma * self.scale < 0.6 || !self.blur_text(s, r, style, sigma, r) {
            self.text(s, r, style);
        }
    }

    /// p635: what `f` draws, set aside as a list to be drawn later (in this painter's pixels, from its own corner). It is made on the spare
    /// context, so it can be made with clips in force here.
    pub fn aside(&mut self, f: impl FnOnce(&mut Painter)) -> Option<ID2D1CommandList> {
        let (dc, sc) = (self.res.dc.clone(), self.scale);
        unsafe {
            let list = dc.CreateCommandList().ok()?;
            dc.SetTarget(&list);
            dc.BeginDraw();
            f(&mut Painter::new(dc.clone(), self.gfx, &mut *self.res, sc, 0.0, 0.0));
            let ok = dc.EndDraw(None, None).is_ok();
            dc.SetTarget(None);
            (ok && list.Close().is_ok()).then_some(list)
        }
    }

    /// p635: where a point of what is drawn now is in the picture (pixels).
    pub fn px_of(&self, x: f32, y: f32) -> (f32, f32) {
        let m = self.local * self.base;
        (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
    }

    /// p635: laid-out words on glass: light ones with the thin edge under them that `text` gives them over something light.
    pub fn words(&self, l: &TextLayout, x: f32, y: f32, c: Color) {
        let drop = self.drop.max(light_edge());
        if drop > 0.01 && c.r.min(c.g).min(c.b) > 0.6 {
            for (dy, a) in [(1.5, 0.16), (0.7, 0.30)] {
                self.draw_layout(l, x, y + dy, Color::black(a * drop * c.a));
            }
        }
        self.draw_layout(l, x, y, c);
    }

    /// Text as glass lettering: a clear body with only a faint white in it, a bright rim just inside its upper left edges and a
    /// dimmer one inside its lower right edges (`rim` is how wide, in logical px; `body` how white the body is, 0 - 1). It is made
    /// in the spare pictures, so false comes back when they cannot be (the text is then to be drawn plainly).
    pub fn glass_text(&mut self, s: &str, r: Rect, style: &TextStyle, rim: f32, body: f32) -> bool {
        if s.is_empty() || style.color.a * self.alpha <= 0.001 {
            return true;
        }
        let sc2 = self.scale;
        let m = (rim + 2.0).ceil();
        let reg = Rect::new(r.x - m, r.y - m, r.w + 2.0 * m, r.h + 2.0 * m);
        let w = ((reg.w * sc2).ceil() as u32 + 2).clamp(2, 2048);
        let h = ((reg.h * sc2).ceil() as u32 + 2).clamp(2, 2048);
        let dc2 = self.res.dc.clone();
        if !self.res.tb.as_ref().is_some_and(|t| t.0 >= w && t.1 >= h) {
            let (cw, ch) = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
            let (Some(a), Some(b)) = (tb_bitmap(&dc2, cw, ch), tb_bitmap(&dc2, cw, ch)) else { return false };
            self.res.tb = Some((cw, ch, a, b));
        }
        let Some((_, _, a, b)) = self.res.tb.clone() else { return false };
        let none = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        let ident = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 };
        unsafe {
            // the text, in white, in the first spare picture
            dc2.SetTarget(&a);
            dc2.BeginDraw();
            dc2.Clear(Some(&none));
            {
                let mut p = Painter::new(dc2.clone(), self.gfx, &mut *self.res, sc2, -reg.x * sc2, -reg.y * sc2);
                p.text(s, r, &TextStyle { color: Color::white(1.0), ..*style });
            }
            let ok = dc2.EndDraw(None, None).is_ok();
            dc2.SetTarget(None);
            if !ok {
                return false;
            }
        }
        let (Ok(ab), Ok(bb)) = (a.cast::<ID2D1Bitmap>(), b.cast::<ID2D1Bitmap>()) else { return false };
        let o = (rim * sc2).round().max(1.0);
        // the second spare picture: the text with itself, pushed (dx, dy), taken out: what is left is a rim on the other side
        let rim_at = |dx: f32, dy: f32| -> bool {
            unsafe {
                dc2.SetTarget(&b);
                dc2.SetTransform(&ident);
                dc2.BeginDraw();
                dc2.Clear(Some(&none));
                dc2.DrawImage(
                    &a,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                dc2.DrawImage(
                    &a,
                    Some(&Vector2 { X: dx, Y: dy }),
                    None,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    D2D1_COMPOSITE_MODE_DESTINATION_OUT,
                );
                let ok = dc2.EndDraw(None, None).is_ok();
                dc2.SetTarget(None);
                ok
            }
        };
        let dest =
            D2D_RECT_F { left: reg.x, top: reg.y, right: reg.x + w as f32 / sc2, bottom: reg.y + h as f32 / sc2 };
        let src = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
        let a0 = self.alpha * style.color.a;
        unsafe {
            self.dc.DrawBitmap(&ab, Some(&dest), a0 * body, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
        }
        for (dx, dy, k) in [(o, o, 0.95f32), (-o, -o, 0.40)] {
            if rim_at(dx, dy) {
                unsafe {
                    self.dc.DrawBitmap(&bb, Some(&dest), a0 * k, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
                }
            }
        }
        true
    }

    fn blur_text(&mut self, s: &str, r: Rect, style: &TextStyle, sigma: f32, area: Rect) -> bool {
        let sp = sigma * self.scale;
        let k = ((sp / 2.5).log2().floor().max(0.0) as u32).min(4);
        let f = (1u32 << k) as f32;
        let sc2 = self.scale / f;
        let m = (sigma * 2.8).ceil();
        let reg = Rect::new(area.x - m, area.y - m, area.w + 2.0 * m, area.h + 2.0 * m);
        let w = ((reg.w * sc2).ceil() as u32 + 2).clamp(2, 2048);
        let h = ((reg.h * sc2).ceil() as u32 + 2).clamp(2, 2048);
        let dc2 = self.res.dc.clone();
        if !self.res.tb.as_ref().is_some_and(|t| t.0 >= w && t.1 >= h) {
            let (cw, ch) = (w.div_ceil(64) * 64, h.div_ceil(64) * 64);
            let (Some(a), Some(b)) = (tb_bitmap(&dc2, cw, ch), tb_bitmap(&dc2, cw, ch)) else { return false };
            self.res.tb = Some((cw, ch, a, b));
        }
        let Some((_, _, a, b)) = self.res.tb.clone() else { return false };
        unsafe {
            dc2.SetTarget(&a);
            dc2.BeginDraw();
            dc2.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            {
                let mut p = Painter::new(dc2.clone(), self.gfx, &mut *self.res, sc2, -reg.x * sc2, -reg.y * sc2);
                p.text(s, r, style);
            }
            let ok = dc2.EndDraw(None, None).is_ok();
            dc2.SetTarget(None);
            if !ok {
                return false;
            }
        }
        let taps = gauss_taps(sp / f);
        let (Ok(ab), Ok(bb)) = (a.cast::<ID2D1Bitmap>(), b.cast::<ID2D1Bitmap>()) else { return false };
        if !gauss_pass(&dc2, &ab, &b, w, h, &taps, true) || !gauss_pass(&dc2, &bb, &a, w, h, &taps, false) {
            return false;
        }
        let dest =
            D2D_RECT_F { left: reg.x, top: reg.y, right: reg.x + w as f32 / sc2, bottom: reg.y + h as f32 / sc2 };
        let src = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
        unsafe {
            self.dc.DrawBitmap(
                &ab,
                Some(&dest),
                self.alpha,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                Some(&src),
                None,
            );
        }
        true
    }
}

impl Res {
    /// Real Gaussian blurs on (true) or the quick shrink-and-stretch blur (false).
    pub fn set_true_blur(&mut self, on: bool) {
        self.true_blur = on;
    }
}

impl<'a> Painter<'a> {
    /// Draw a snapshot, shifted by (`dx`, `dy`), with the painter's alpha times `opacity`.
    pub fn snapshot(&self, s: &Snapshot, dx: f32, dy: f32, opacity: f32) {
        let a = opacity * self.alpha;
        if a <= 0.002 {
            return;
        }
        let (x, y) = (s.rect.x + dx, s.rect.y + dy);
        let k = 1.0 / self.scale;
        let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y };
        unsafe {
            s.brush.SetTransform(&m);
            s.brush.SetOpacity(a);
            self.dc.FillRectangle(&rf(Rect::new(x, y, s.rect.w, s.rect.h)), &s.brush);
        }
    }
}

impl<'a> Painter<'a> {
    /// Draw a snapshot scaled about its own centre by `sc`, shifted by (`dx`, `dy`); `soft` picks
    /// the blurred copy (falls back to the sharp one when there is none).
    pub fn snapshot_scaled(&self, s: &Snapshot, sc: f32, dx: f32, dy: f32, opacity: f32, soft: bool) {
        let a = opacity * self.alpha;
        if a <= 0.002 || sc <= 0.01 {
            return;
        }
        let (w, h) = (s.rect.w * sc, s.rect.h * sc);
        let x = s.rect.x + (s.rect.w - w) * 0.5 + dx;
        let y = s.rect.y + (s.rect.h - h) * 0.5 + dy;
        let soft_brush = if soft { s.soft.as_ref() } else { None };
        let k = if soft_brush.is_some() { 4.0 } else { 1.0 } * sc / self.scale;
        let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y };
        unsafe {
            match soft_brush {
                Some(b) => {
                    b.SetTransform(&m);
                    b.SetOpacity(a);
                    self.dc.FillRectangle(&rf(Rect::new(x, y, w, h)), b);
                }
                None => {
                    s.brush.SetTransform(&m);
                    s.brush.SetOpacity(a);
                    self.dc.FillRectangle(&rf(Rect::new(x, y, w, h)), &s.brush);
                }
            }
        }
    }
}

impl<'a> Painter<'a> {
    /// Like `snapshot`, but the soft (blurred) copy of the picture. Falls back to the sharp
    /// picture if there is no soft copy.
    pub fn snapshot_soft(&self, s: &Snapshot, dx: f32, dy: f32, opacity: f32) {
        let Some(soft) = &s.soft else {
            self.snapshot(s, dx, dy, opacity);
            return;
        };
        let a = opacity * self.alpha;
        if a <= 0.002 {
            return;
        }
        let (x, y) = (s.rect.x + dx, s.rect.y + dy);
        let k = 4.0 / self.scale;
        let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y };
        unsafe {
            soft.SetTransform(&m);
            soft.SetOpacity(a);
            self.dc.FillRectangle(&rf(Rect::new(x, y, s.rect.w, s.rect.h)), soft);
        }
    }
}

const SHADOW_R: f32 = 34.0; // corner radius baked into the bitmap (DIPs)
const SHADOW_B: f32 = 22.0; // blur extent (DIPs)
const SHADOW_SCALE: f32 = 2.0; // bitmap pixels per DIP

/// Black gaussian falloff *outside* a rounded rect; transparent inside, so
/// it never darkens translucent glass drawn on top.
/// p565: the lens (see `Painter::lens_under`): how much larger it shows things in its middle, how hard it draws them
/// in toward the middle at its rim, and the most it moves anything (shares of its radius).
const LENS_MAG: f32 = 1.15;
const LENS_BEND: f32 = 0.32;
const LENS_MOST: f32 = 0.5;

/// p565: a picture's settings for the lens (plain colour, premultiplied).
fn lens_props() -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    }
}

/// p565: the lens's map, `w` x `h` px with its middle at (`ox`, `oy`) and radius `dr`: for each pixel, where it looks
/// (red sideways, green up and down; half way is "here"). Inside the lens a point a share `u` of the radius out shows
/// what lies `u / LENS_MAG - LENS_BEND * u^4` out (larger in the middle; drawn in, and turned round, at the rim).
fn lens_map(w: u32, h: u32, ox: f32, oy: f32, dr: f32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let most = (LENS_MOST * dr).max(0.5);
    let to8 = |v: f32| ((0.5 + v / (2.0 * most)).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    for y in 0..h {
        for x in 0..w {
            let (vx, vy) = (x as f32 + 0.5 - ox, y as f32 + 0.5 - oy);
            let u = (vx * vx + vy * vy).sqrt() / dr.max(0.5);
            let (mx, my) = if u < 1.0 {
                let uu = u.max(1e-4);
                let f = (uu / LENS_MAG - LENS_BEND * uu.powi(4)) / uu - 1.0;
                (f * vx, f * vy)
            } else {
                (0.0, 0.0)
            };
            let i = ((y * w + x) * 4) as usize;
            px[i] = 128;
            px[i + 1] = to8(my);
            px[i + 2] = to8(mx);
            px[i + 3] = 255;
        }
    }
    px
}

/// The app's one blue for a surface that carries white words (a main button, a chosen row): at rest, under the pointer and held
/// down. White on them is 4.0, 4.4 and 4.9 to 1; it only ever gets darker, so the words never get harder to read.
/// p631: 0, 122, 255: the one blue of macOS 27, the same in its menus, dialogs, switches and Control Center, light and dark (as
/// measured there; the app had four that were nearly alike).
pub const WORDS_BLUE: Color = Color::rgba(0.0, 0.478, 1.0, 1.0);

/// p635: the accents a Mac offers: the name, the colour while the screen is light and while it is dark (read off nineteen pictures of
/// macOS 27, each with a menu open: the row that is pointed at has exactly this colour, its words are white on every one of them).
pub const ACCENTS: [(&str, u32, u32); 8] = [
    ("Blue", 0x007AFF, 0x007AFF),
    ("Purple", 0x953D96, 0xA550A7),
    ("Pink", 0xF74F9E, 0xF74F9E),
    ("Red", 0xE0383E, 0xFF5257),
    ("Orange", 0xF7821B, 0xF7821B),
    ("Yellow", 0xFFC726, 0xFFC600),
    ("Green", 0x62BA46, 0x62BA46),
    ("Graphite", 0x989898, 0x8C8C8C),
];
/// The one in use, for a light screen and for a dark one, and whether the screen is light.
static ACCENT: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0x007AFF) }; 2];
static ACCENT_LIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Which of `ACCENTS` the setting `s` ("#RRGGBB") is. The six the app offered before count as their neighbours here.
pub fn accent_of(s: &str) -> Option<usize> {
    let v = u32::from_str_radix(s.trim().trim_start_matches('#'), 16).ok()?;
    let v = match v {
        0x0A84FF => 0x007AFF,
        0xBF5AF2 => 0x953D96,
        0xFF375F => 0xE0383E,
        0xFF9F0A => 0xF7821B,
        0x34C759 => 0x62BA46,
        v => v,
    };
    ACCENTS.iter().position(|a| a.1 == v || a.2 == v)
}

/// The accent of the settings: "auto" is blue, as "Multicolour" on a Mac, a colour that is none of Apple's is taken as it is.
pub fn set_accent(s: &str) {
    let (light, dark) = match (accent_of(s), Color::parse(s)) {
        (Some(i), _) => (ACCENTS[i].1, ACCENTS[i].2),
        (None, Some(c)) => {
            let of = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
            let v = of(c.r) << 16 | of(c.g) << 8 | of(c.b);
            (v, v)
        }
        _ => (0x007AFF, 0x007AFF),
    };
    ACCENT[0].store(light, std::sync::atomic::Ordering::Relaxed);
    ACCENT[1].store(dark, std::sync::atomic::Ordering::Relaxed);
}

/// Whether Windows' apps are light: purple, red, yellow and graphite are a little different then.
pub fn set_accent_light(on: bool) {
    ACCENT_LIGHT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// p635: the accent colour, for what follows it on a Mac: the row of a menu that is pointed at, main buttons, switches and lines that are
/// on, the ring round a field, the caret, chosen words, and Wi-Fi's, Bluetooth's and AirDrop's symbols. Never for glass, words or the dock.
pub fn accent() -> Color {
    match ACCENT[usize::from(!ACCENT_LIGHT.load(std::sync::atomic::Ordering::Relaxed))]
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        0x007AFF => WORDS_BLUE,
        v => Color::hex(v),
    }
}

/// The accent under the pointer, and held down (as much darker as the blue).
pub fn accent_lit() -> Color {
    let c = accent();
    Color::rgba(c.r * 0.95, c.g * 0.95, c.b * 0.95, c.a)
}
pub fn accent_held() -> Color {
    let c = accent();
    Color::rgba(c.r * 0.902, c.g * 0.902, c.b * 0.902, c.a)
}
/// The accent for small words on something dark.
pub fn accent_words() -> Color {
    accent().lerp(Color::white(1.0), 0.42)
}

/// How dark the shade behind small words on clear glass is: over a white page it brings them from about 3.8:1 to 4.5:1.
pub const TEXT_SHADE: f32 = 0.14;
/// p627: how much of it the words need on the glass they are on now: none on glass where white words stand out by themselves (4.5 to 1), as on
/// all of Apple's (it was a dark smudge round them there); all of it on lighter glass, or where the glass's colour is not known.
fn shade_need() -> f32 {
    OVER.with(|c| c.get()).map_or(1.0, |o| {
        let t = ((o[0][0] * 0.2126 + o[0][1] * 0.7152 + o[0][2] * 0.0722 - 0.43) / 0.07).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    })
}

/// p629: how light the glass is that the next things are drawn on (none: not known).
pub fn glass_light() -> Option<f32> {
    OVER.with(|c| c.get()).map(|o| o[0][0] * 0.2126 + o[0][1] * 0.7152 + o[0][2] * 0.0722)
}

/// p629: how much of the fine dark edge white words get on the glass they are on: none on dark and middling glass, as Apple's; all of it where
/// the glass is nearly as light as they are.
fn light_edge() -> f32 {
    let t = ((glass_light().unwrap_or(0.0) - 0.48) / 0.22).clamp(0.0, 1.0);
    0.62 * t * t * (3.0 - 2.0 * t) * (1.0 - ink())
}

/// The largest words that get it (points); larger ones stand out enough by their size.
const SHADE_MAX: f32 = 18.0;
/// How many pixels wide and tall its picture is.
const SHADE_N: usize = 32;

/// The soft shade's picture: full in the middle, falling smoothly to nothing at every side.
fn make_text_shade(dc: &ID2D1DeviceContext) -> Option<ID2D1Bitmap1> {
    let mut px = vec![0u8; SHADE_N * SHADE_N * 4];
    let half = SHADE_N as f32 * 0.5;
    let fall = |i: usize| {
        let t = ((half - (i as f32 + 0.5 - half).abs()) / half).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    for y in 0..SHADE_N {
        for x in 0..SHADE_N {
            px[(y * SHADE_N + x) * 4 + 3] = (fall(x) * fall(y) * 255.0).round() as u8;
            // premultiplied black
        }
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    let size = D2D_SIZE_U { width: SHADE_N as u32, height: SHADE_N as u32 };
    unsafe { dc.CreateBitmap(size, Some(px.as_ptr() as *const _), (SHADE_N * 4) as u32, &props).ok() }
}

/// p627: how many pixels of its picture a soft shadow's softness is (see `shadow_soft`).
const SOFT_CELLS: f32 = 3.2;

/// p627: how dark each pixel of a soft shadow is: a rounded shape `w` x `h` with `pad` round it, each pixel `cell` wide.
fn soft_shadow_cells((w, h): (f32, f32), rad: f32, cell: f32, pad: f32) -> (usize, usize, Vec<f32>) {
    let (cw, ch) =
        (((w + 2.0 * pad) / cell).round().max(1.0) as usize, ((h + 2.0 * pad) / cell).round().max(1.0) as usize);
    let (sx, sy) = ((w + 2.0 * pad) / cw as f32, (h + 2.0 * pad) / ch as f32);
    let mut a = vec![0f32; cw * ch];
    for (i, v) in a.iter_mut().enumerate() {
        let x = ((i % cw) as f32 + 0.5) * sx - w * 0.5 - pad;
        let y = ((i / cw) as f32 + 0.5) * sy - h * 0.5 - pad;
        let (qx, qy) = (x.abs() - w * 0.5 + rad, y.abs() - h * 0.5 + rad);
        let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
        *v = (0.5 - d / cell).clamp(0.0, 1.0);
    }
    let n = (3.0 * SOFT_CELLS).ceil() as isize;
    let k: Vec<f32> = (-n..=n).map(|i| (-(i * i) as f32 / (2.0 * SOFT_CELLS * SOFT_CELLS)).exp()).collect();
    let all: f32 = k.iter().sum();
    for (step, count, line, len) in [(1, ch, cw, cw), (cw, cw, 1, ch)] {
        let mut row = vec![0f32; len];
        for l in 0..count {
            let from = l * line;
            for (i, r) in row.iter_mut().enumerate() {
                *r = a[from + i * step];
            }
            for i in 0..len {
                let s: f32 = k
                    .iter()
                    .enumerate()
                    .filter_map(|(j, k)| row.get((i as isize + j as isize - n) as usize).map(|v| v * k))
                    .sum();
                a[from + i * step] = s / all;
            }
        }
    }
    (cw, ch, a)
}

/// p627: a soft shadow's picture (premultiplied black).
fn make_soft_shadow(dc: &ID2D1DeviceContext, size: (f32, f32), rad: f32, cell: f32, pad: f32) -> Option<ID2D1Bitmap1> {
    let (w, h, a) = soft_shadow_cells(size, rad, cell, pad);
    let px: Vec<u8> = a.iter().flat_map(|v| [0, 0, 0, (v * 255.0).round() as u8]).collect();
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    let size = D2D_SIZE_U { width: w as u32, height: h as u32 };
    unsafe { dc.CreateBitmap(size, Some(px.as_ptr() as *const _), (w * 4) as u32, &props).ok() }
}

/// p554: the wide shadow's corner radius and fall (DIPs; its picture is one pixel per DIP).
const WIDE_R: f32 = 8.0;
const WIDE_B: f32 = 30.0;

/// p554: the wide shadow's picture: a rounded rect, filled, with a long Gaussian fall outside it.
fn make_wide_shadow(dc: &ID2D1DeviceContext) -> Option<ID2D1Bitmap1> {
    let corner = WIDE_R + WIDE_B;
    let n = (2.0 * corner + 2.0) as usize;
    let c = n as f32 * 0.5;
    let half = c - WIDE_B;
    // p564: strong right at the edge, then a quick, smooth fall (an exponential, rounded off where it starts and eased
    // to nothing where it ends), not a long Gaussian haze
    let tau = WIDE_B / 4.3;
    let mut px = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let qx = ((x as f32 + 0.5 - c).abs() - (half - WIDE_R)).max(0.0);
            let qy = ((y as f32 + 0.5 - c).abs() - (half - WIDE_R)).max(0.0);
            let d = (qx * qx + qy * qy).sqrt() - WIDE_R;
            let a = if d <= 0.0 {
                1.0
            } else {
                let e = ((d * d + 4.0).sqrt() - 2.0) / tau;
                let t = ((d - 0.55 * WIDE_B) / (0.45 * WIDE_B)).clamp(0.0, 1.0);
                (-e).exp() * (1.0 - t * t * (3.0 - 2.0 * t))
            };
            px[(y * n + x) * 4 + 3] = (a * 255.0).round() as u8; // premultiplied black
        }
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe {
        dc.CreateBitmap(
            D2D_SIZE_U { width: n as u32, height: n as u32 },
            Some(px.as_ptr() as *const _),
            (n * 4) as u32,
            &props,
        )
        .ok()
    }
}

fn make_shadow_bitmap(dc: &ID2D1DeviceContext, corner_n: f32) -> Option<ID2D1Bitmap1> {
    let corner = (SHADOW_R + SHADOW_B) * SHADOW_SCALE;
    let n = (2.0 * corner + 2.0) as usize;
    let c = n as f32 * 0.5;
    let half = c - SHADOW_B * SHADOW_SCALE; // half-extent of the shape
    let r = SHADOW_R * SHADOW_SCALE;
    let sigma = SHADOW_B * SHADOW_SCALE / 2.6;
    let mut px = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let qx = ((x as f32 + 0.5 - c).abs() - (half - r)).max(0.0);
            let qy = ((y as f32 + 0.5 - c).abs() - (half - r)).max(0.0);
            let d = (qx.powf(corner_n) + qy.powf(corner_n)).powf(1.0 / corner_n) - r;
            let a = if d <= 0.0 { 0.0 } else { (-0.5 * (d / sigma).powi(2)).exp() * (d / 1.5).min(1.0) };
            px[(y * n + x) * 4 + 3] = (a * 255.0).round() as u8; // premultiplied black
        }
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe {
        dc.CreateBitmap(
            D2D_SIZE_U { width: n as u32, height: n as u32 },
            Some(px.as_ptr() as *const _),
            (n * 4) as u32,
            &props,
        )
        .ok()
    }
}

/// The Alcove notch silhouette as a list of points: exactly the shape `notch_path` draws (ears, narrowing
/// walls, squircle bottom corners) when `steps` is 20, so a shadow built from it fits with no gap.
#[allow(clippy::too_many_arguments)]
fn notch_outline(
    x0: f32,
    x1: f32,
    h: f32,
    r: f32,
    ex: f32,
    ey: f32,
    _tp: f32,
    cn: f32,
    en: f32,
    steps: usize,
) -> Vec<(f32, f32)> {
    let se = |n: f32, i: usize| {
        let t = i as f32 / steps as f32 * std::f32::consts::FRAC_PI_2;
        (t.cos().max(0.0).powf(2.0 / n), t.sin().max(0.0).powf(2.0 / n))
    };
    let mut v = Vec::with_capacity(4 * steps + 8);
    v.push((x0 - ex, 0.0));
    if ex > 0.0 {
        for i in 1..=steps {
            let (c, s) = se(en, steps - i);
            v.push((x0 - ex + ex * c, ey - ey * s));
        }
    }
    // the walls run straight down to the bottom corners
    v.push((x0, h - r));
    if r > 0.0 {
        for i in 1..=steps {
            let (c, s) = se(cn, i);
            v.push((x0 + r - r * c, h - r + r * s));
        }
    }
    v.push((x1 - r, h));
    if r > 0.0 {
        for i in 1..=steps {
            let (c, s) = se(cn, i);
            v.push((x1 - r + r * s, h - r + r * c));
        }
    }
    v.push((x1, ey));
    if ex > 0.0 {
        for i in 1..=steps {
            let (c, s) = se(en, i);
            v.push((x1 + ex - ex * c, ey - ey * s));
        }
    }
    v
}

/// Helper to build path geometries without exposing the sink everywhere.
pub struct PathBuilder {
    sink: ID2D1GeometrySink,
    open: std::cell::Cell<bool>,
    /// p592: the painter's smoothing for smooth corners.
    smoothing: f32,
    /// p594: where the outline has got to (see `here`), and where it began (see `end`).
    at: std::cell::Cell<(f32, f32)>,
    from: std::cell::Cell<(f32, f32)>,
}

impl PathBuilder {
    /// p625: a shape inside another one is a hole in it (said before the first of them is begun).
    fn holes(&self) {
        unsafe { self.sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE) };
    }

    /// p594: (x, y) is where the outline already is. A piece that goes nowhere is left out: Direct2D works out the soft
    /// edge from each piece's direction, and one of no length has none, so the edge came out bent where it sat (a
    /// capsule's round ends a part of a pixel higher than its flat middle, and the bottom edge's softness sloping off).
    fn here(&self, x: f32, y: f32) -> bool {
        let (ax, ay) = self.at.get();
        // (a hundredth of a dip: far too little to see, and more than the rounding of a far-off point)
        self.open.get() && (x - ax).abs() < 0.01 && (y - ay).abs() < 0.01
    }
    /// p594: a piece's end, put exactly on the outline's start when it comes back there (rounding left it a hair off,
    /// and the closing piece between was one of no length).
    fn end(&self, x: f32, y: f32) -> (f32, f32) {
        let (fx, fy) = self.from.get();
        if self.open.get() && (x - fx).abs() < 0.01 && (y - fy).abs() < 0.01 {
            (fx, fy)
        } else {
            (x, y)
        }
    }
    pub fn move_to(&self, x: f32, y: f32) {
        unsafe {
            if self.open.get() {
                self.sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            self.sink.BeginFigure(v2(x, y), D2D1_FIGURE_BEGIN_FILLED);
        }
        self.open.set(true);
        self.at.set((x, y));
        self.from.set((x, y));
    }
    pub fn line_to(&self, x: f32, y: f32) {
        let (x, y) = self.end(x, y);
        if self.here(x, y) {
            return;
        }
        unsafe { self.sink.AddLine(v2(x, y)) }
        self.at.set((x, y));
    }
    /// Circular arc to (x, y).
    pub fn arc_to(&self, x: f32, y: f32, radius: f32, clockwise: bool) {
        let (x, y) = self.end(x, y);
        if self.here(x, y) {
            return;
        }
        self.at.set((x, y));
        unsafe {
            self.sink.AddArc(&D2D1_ARC_SEGMENT {
                point: v2(x, y),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: if clockwise {
                    D2D1_SWEEP_DIRECTION_CLOCKWISE
                } else {
                    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                },
                arcSize: D2D1_ARC_SIZE_SMALL,
            })
        }
    }
    pub fn arc_to_ex(&self, x: f32, y: f32, radius: f32, clockwise: bool, large: bool) {
        let (x, y) = self.end(x, y);
        if self.here(x, y) {
            return;
        }
        self.at.set((x, y));
        unsafe {
            self.sink.AddArc(&D2D1_ARC_SEGMENT {
                point: v2(x, y),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: if clockwise {
                    D2D1_SWEEP_DIRECTION_CLOCKWISE
                } else {
                    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                },
                arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
            })
        }
    }

    /// The outline of a stroked arc with round caps (`start` clockwise from 12 o'clock, `sweep` > 0).
    pub fn arc_stroke(&self, cx: f32, cy: f32, radius: f32, start: f32, sweep: f32, width: f32) {
        let end = start + sweep;
        let h = width * 0.5;
        let pt = |a: f32, r: f32| (cx + r * a.sin(), cy - r * a.cos());
        let large = sweep > std::f32::consts::PI;
        let ri = (radius - h).max(0.0);
        let (x, y) = pt(start, radius + h);
        self.move_to(x, y);
        let (x, y) = pt(end, radius + h);
        self.arc_to_ex(x, y, radius + h, true, large);
        let (x, y) = pt(end, ri);
        self.arc_to(x, y, h, true); // end cap
        let (x, y) = pt(start, ri);
        self.arc_to_ex(x, y, ri, false, large);
        let (x, y) = pt(start, radius + h);
        self.arc_to(x, y, h, true); // start cap
        self.close();
    }

    /// Closed rounded-rect figure. Opposite windings punch holes (winding fill).
    /// A rounded rectangle with smooth corners (Apple's continuous corners, full smoothing): each corner starts
    /// curving two radii from it and eases all the way into the corner, so the bend has no sudden start.
    /// Where there is no room (a capsule), the smoothing shrinks until the corner is a plain round one. Clockwise.
    pub fn smooth_rounded_rect(&self, r: Rect, radius: f32) {
        self.smooth_outline(r, radius, false);
    }

    /// The same outline, counter-clockwise (for the hole of a ring).
    pub fn smooth_rounded_rect_ccw(&self, r: Rect, radius: f32) {
        self.smooth_outline(r, radius, true);
    }

    fn smooth_outline(&self, r: Rect, radius: f32, ccw: bool) {
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        if rad <= 0.01 {
            self.round_arcs_rect(r, 0.0, !ccw);
            return;
        }
        // how far along each edge the corner reaches, and its smoothing, within the room there is
        // (p627: the room of each edge by itself: a pill eases into its round ends from its long sides, as Apple's, see `pill_edge`)
        let most = long_smoothing(self.smoothing, r.w.min(r.h) * 0.5 / rad - 1.0);
        let half = |room: f32| {
            let s = most.min((room / rad - 1.0).max(0.0));
            (s, corner_half(rad, s, ((1.0 + s) * rad).min(room)))
        };
        let (wide, tall) = (half(r.w * 0.5), half(r.h * 0.5));
        // one corner in its own frame: u along the edge it comes from, v along the edge it goes to; `at` maps it
        // into place. Points are (distance from the corner along the first edge, along the second).
        let corner = |at: &dyn Fn(f32, f32) -> (f32, f32), first: bool, across: bool| {
            // from the first edge, a curve into the arc, the arc, and a curve out to the second edge
            // (`across`: the first edge is the top or the foot)
            let ((s1, pts), (s2, to)) = if across { (wide, tall) } else { (tall, wide) };
            let (end, out) = ((to[3].1, to[3].0), [(0.0, to[2].0), (0.0, to[1].0), (0.0, to[0].0)]);
            let (x0, y0) = at(pts[0].0, pts[0].1);
            if first {
                self.move_to(x0, y0);
            } else {
                self.line_to(x0, y0);
            }
            let c1 = at(pts[1].0, pts[1].1);
            let c2 = at(pts[2].0, pts[2].1);
            let e1 = at(pts[3].0, pts[3].1);
            self.cubic_to(c1.0, c1.1, c2.0, c2.1, e1.0, e1.1);
            let e2 = at(end.0, end.1);
            if s1 + s2 < 1.998 {
                self.arc_to(e2.0, e2.1, rad, !ccw);
            }
            let o1 = at(out[0].0, out[0].1);
            let o2 = at(out[1].0, out[1].1);
            let o3 = at(out[2].0, out[2].1);
            self.cubic_to(o1.0, o1.1, o2.0, o2.1, o3.0, o3.1);
        };
        let (l, t, rt, bt) = (r.x, r.y, r.right(), r.bottom());
        if !ccw {
            corner(&|u, v| (rt - u, t + v), true, true);
            corner(&|u, v| (rt - v, bt - u), false, false);
            corner(&|u, v| (l + u, bt - v), false, true);
            corner(&|u, v| (l + v, t + u), false, false);
        } else {
            corner(&|u, v| (l + u, t + v), true, true);
            corner(&|u, v| (l + v, bt - u), false, false);
            corner(&|u, v| (rt - u, bt - v), false, true);
            corner(&|u, v| (rt - v, t + u), false, false);
        }
        self.close();
    }

    /// p593: a rounded rectangle has Apple's smooth corners, at the painter's smoothing (a capsule stays a capsule).
    pub fn rounded_rect(&self, r: Rect, radius: f32, clockwise: bool) {
        self.smooth_outline(r, radius, !clockwise);
    }

    /// The same shape with plain circular corners (only for a plain rectangle now).
    fn round_arcs_rect(&self, r: Rect, radius: f32, clockwise: bool) {
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        let (l, t, rt, b) = (r.x, r.y, r.right(), r.bottom());
        if clockwise {
            self.move_to(l + rad, t);
            self.line_to(rt - rad, t);
            self.arc_to(rt, t + rad, rad, true);
            self.line_to(rt, b - rad);
            self.arc_to(rt - rad, b, rad, true);
            self.line_to(l + rad, b);
            self.arc_to(l, b - rad, rad, true);
            self.line_to(l, t + rad);
            self.arc_to(l + rad, t, rad, true);
        } else {
            self.move_to(l + rad, t);
            self.arc_to(l, t + rad, rad, false);
            self.line_to(l, b - rad);
            self.arc_to(l + rad, b, rad, false);
            self.line_to(rt - rad, b);
            self.arc_to(rt, b - rad, rad, false);
            self.line_to(rt, t + rad);
            self.arc_to(rt - rad, t, rad, false);
            self.line_to(l + rad, t);
        }
        self.close();
    }

    pub fn circle(&self, cx: f32, cy: f32, r: f32, clockwise: bool) {
        self.move_to(cx, cy - r);
        self.arc_to(cx, cy + r, r, clockwise);
        self.arc_to(cx, cy - r, r, clockwise);
        self.close();
    }

    /// Closed polygon with corners rounded by `radius`.
    pub fn rounded_poly(&self, pts: &[(f32, f32)], radius: f32) {
        let n = pts.len();
        if n < 3 {
            return;
        }
        let corner = |i: usize| {
            let (x, y) = pts[i];
            let (px, py) = pts[(i + n - 1) % n];
            let (nx, ny) = pts[(i + 1) % n];
            let lp = ((px - x).powi(2) + (py - y).powi(2)).sqrt().max(0.001);
            let ln = ((nx - x).powi(2) + (ny - y).powi(2)).sqrt().max(0.001);
            let r0 = radius.min(lp * 0.5).min(ln * 0.5);
            // p593: smooth corners: the bend starts further out (up to 1 + smoothing times the radius, as room
            // allows) and its curve holds closer to the corner, so it eases in with no sudden start
            let r = (radius * (1.0 + self.smoothing)).min(lp * 0.5).min(ln * 0.5).max(r0);
            let k = if r0 > 0.01 { (2.0 / 3.0 + 0.297 * (r / r0 - 1.0)).clamp(2.0 / 3.0, 0.85) } else { 2.0 / 3.0 };
            ((x + (px - x) / lp * r, y + (py - y) / lp * r), (x + (nx - x) / ln * r, y + (ny - y) / ln * r), k)
        };
        let (_, out0, _) = corner(0);
        self.move_to(out0.0, out0.1);
        for i in (1..n).chain(std::iter::once(0)) {
            let (inp, out, k) = corner(i);
            let (vx, vy) = pts[i];
            self.line_to(inp.0, inp.1);
            self.cubic_to(
                inp.0 + (vx - inp.0) * k,
                inp.1 + (vy - inp.1) * k,
                out.0 + (vx - out.0) * k,
                out.1 + (vy - out.1) * k,
                out.0,
                out.1,
            );
        }
        self.close();
    }

    pub fn cubic_to(&self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        // (p594: a curve of no length (a capsule's smooth corner has two) is left out, as a line of none is)
        let (x, y) = self.end(x, y);
        if self.here(x, y) && self.here(x1, y1) && self.here(x2, y2) {
            return;
        }
        unsafe {
            self.sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v2(x1, y1), point2: v2(x2, y2), point3: v2(x, y) })
        }
        self.at.set((x, y));
    }
    pub fn quad_to(&self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x, y) = self.end(x, y);
        if self.here(x, y) && self.here(cx, cy) {
            return;
        }
        unsafe { self.sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v2(cx, cy), point2: v2(x, y) }) }
        self.at.set((x, y));
    }
    pub fn close(&self) {
        if self.open.get() {
            unsafe { self.sink.EndFigure(D2D1_FIGURE_END_CLOSED) };
            self.open.set(false);
        }
    }
    fn finish(&self) {
        self.close();
    }
}

/// p593: a smooth rounded rectangle as a geometry of its own, for Windows' composition shapes (which can only round
/// corners as circles). Made with a factory kept for it on the thread that asks.
pub fn smooth_rr_geometry(r: Rect, rad: f32, sm: f32) -> Option<ID2D1Geometry> {
    thread_local! {
        static FACTORY: Option<ID2D1Factory1> = unsafe {
            D2D1CreateFactory::<ID2D1Factory1>(D2D1_FACTORY_TYPE_MULTI_THREADED, Some(&D2D1_FACTORY_OPTIONS::default())).ok()
        };
    }
    FACTORY.with(|f| unsafe {
        let path = f.as_ref()?.CreatePathGeometry().ok()?;
        let sink = path.Open().ok()?;
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let b = PathBuilder {
            sink: sink.clone(),
            open: std::cell::Cell::new(false),
            smoothing: sm.clamp(0.0, 1.0),
            at: std::cell::Cell::new((0.0, 0.0)),
            from: std::cell::Cell::new((0.0, 0.0)),
        };
        b.smooth_rounded_rect(r, rad);
        b.finish();
        sink.Close().ok()?;
        path.cast().ok()
    })
}

/// p593: the notch's bottom corners in the usual look, Apple's smooth corners: how far each reaches along its edges and
/// the power of its curve (|x|^n + |y|^n = 1), for a notch `w` x `h` with corner radius `r` and ears `ear` tall.
/// The ears keep their size and get the same smoothing (`EAR_SMOOTH_N`).
pub fn notch_corner(w: f32, h: f32, r: f32, ear: f32) -> (f32, f32) {
    let h = h.max(1.0);
    let e = ear.min(h * 0.5).max(0.0);
    let r = r.min(w * 0.5).min(h - e).max(0.0);
    smooth_corner_shape(r, (w * 0.5).min(h - e).max(0.0), SMOOTHING)
}
/// p593: the curve of the notch's ears in the usual look (same reach as before, Apple's smoothing).
pub const EAR_SMOOTH_N: f32 = 2.0 + 2.55 * SMOOTHING;

/// How square the bottom corners of the Alcove notch are: the curve is a superellipse, |x|^n + |y|^n = 1
/// (2 is a circle, 4 a squircle). Measured from the reference notch: about 3.1.
pub const CORNER_N: f32 = 3.1;
/// The same for the concave ears at the top (a little softer than a circle).
const EAR_N: f32 = 2.3;
/// An ear is taller than it is wide: about 2.2 times on the small closed notch, easing to about 1.36 times
/// on a tall open one (measured from the reference).
fn ear_tall(h: f32) -> f32 {
    2.2 - 1.05 * ((h - 40.0) / 80.0).clamp(0.0, 1.0)
}
/// How far (in px, per side) the side walls of a tall Alcove notch lean inward by the bottom.
pub const WALL_TAPER: f32 = 0.0;
pub fn wall_taper(h: f32) -> f32 {
    if crate::ui::look_alcove() {
        ((h - 70.0) / 90.0).clamp(0.0, 1.0) * WALL_TAPER
    } else {
        0.0
    }
}

/// The corner curve of the open Alcove notch is much squarer than that of the small closed one: measured from
/// the reference, a superellipse with n = 3.1 on the closed notch and about 7.07 on the big open one.
const OPEN_CORNER_N: f32 = 5.9;
/// `n` for a bottom corner of radius `r` (px): eases from the closed shape to the open one as the radius grows.
pub fn corner_n(r: f32) -> f32 {
    let k = ((r - 14.0) / 26.0).clamp(0.0, 1.0);
    let k = k * k * (3.0 - 2.0 * k);
    CORNER_N + (OPEN_CORNER_N - CORNER_N) * k
}

/// Notch silhouette: flush with the top edge, concave "ears" where it meets
/// the screen edge and rounded bottom corners. In the Alcove look the corners are squircles and the
/// ears long and soft (see `CORNER_N`); everything else keeps plain circular arcs.
pub fn notch_path(p: &Painter, body: Rect, bottom_radius: f32, ear: f32) -> Option<ID2D1Geometry> {
    let x0 = body.x;
    let x1 = body.right();
    let h = body.h.max(1.0);
    let r = bottom_radius.min(body.w * 0.5).min(h - ear.min(h * 0.5)).max(0.0);
    let e = ear.min(h * 0.5).max(0.0);
    // Dynamic Island: a floating body, rounded on all four corners
    if crate::ui::island() {
        let rr = bottom_radius.min(body.w * 0.5).min(h * 0.5).max(0.0);
        // p593: Apple's smooth corners (a pill stays a pill)
        return p.path(|b| b.rounded_rect(Rect::new(x0, 0.0, x1 - x0, h), rr, true));
    }
    // (a full half-circle, the round bubbles, stays a circle)
    if crate::ui::look_alcove() && r * 2.0 < body.w - 0.5 {
        let ex = e;
        let ey = (e * ear_tall(h)).min(h * 0.5);
        let r = r.min(h - ey).max(0.0);
        let _tp = wall_taper(h);
        let cn = corner_n(r);
        const STEPS: usize = 20;
        // a point a quarter of the way round a superellipse: (cos^(2/n), sin^(2/n)) for t in 0..1
        let se = |n: f32, i: usize| {
            let t = i as f32 / STEPS as f32 * std::f32::consts::FRAC_PI_2;
            (t.cos().max(0.0).powf(2.0 / n), t.sin().max(0.0).powf(2.0 / n))
        };
        let squircle = p.path(|b| {
            b.move_to(x0 - ex, 0.0);
            if ex > 0.0 {
                // left ear: from the top edge, round to the side wall
                for i in 1..=STEPS {
                    let (c, s) = se(EAR_N, STEPS - i);
                    b.line_to(x0 - ex + ex * c, ey - ey * s);
                }
            }
            // the walls run straight down to the bottom corners
            b.line_to(x0, h - r);
            if r > 0.0 {
                // bottom left
                for i in 1..=STEPS {
                    let (c, s) = se(cn, i);
                    b.line_to(x0 + r - r * c, h - r + r * s);
                }
            }
            b.line_to(x1 - r, h);
            if r > 0.0 {
                // bottom right
                for i in 1..=STEPS {
                    let (c, s) = se(cn, i);
                    b.line_to(x1 - r + r * s, h - r + r * c);
                }
            }
            b.line_to(x1, ey);
            if ex > 0.0 {
                // right ear
                for i in 1..=STEPS {
                    let (c, s) = se(EAR_N, i);
                    b.line_to(x1 + ex - ex * c, ey - ey * s);
                }
            }
            b.close();
        });
        if squircle.is_some() {
            return squircle;
        }
    }
    // p593: the usual look has Apple's smooth corners: the bottom corners reach a little further along the edges and
    // ease in with no sudden start, the ears keep their size and are eased the same way (a full half-circle, the round
    // bubbles, stays a circle)
    if r * 2.0 < body.w - 0.5 {
        let (pr, cn) = notch_corner(body.w, h, bottom_radius, ear);
        // (p636: the Droppy look's are plain quarter circles, as in its films)
        let en = if crate::ui::look_droppy() { 2.05 } else { EAR_SMOOTH_N };
        let pts = notch_outline(x0, x1, h, pr, e, e, 0.0, cn, en, 24);
        if let Some(g) = p.path(|b| {
            b.move_to(pts[0].0, pts[0].1);
            for &(x, y) in &pts[1..] {
                b.line_to(x, y);
            }
            b.close();
        }) {
            return Some(g);
        }
    }
    p.path(|b| {
        b.move_to(x0 - e, 0.0);
        if e > 0.0 {
            b.arc_to(x0, e, e, true);
        }
        b.line_to(x0, h - r);
        if r > 0.0 {
            b.arc_to(x0 + r, h, r, false);
        }
        b.line_to(x1 - r, h);
        if r > 0.0 {
            b.arc_to(x1, h - r, r, false);
        }
        b.line_to(x1, e);
        if e > 0.0 {
            b.arc_to(x1 + e, 0.0, e, true);
        }
        b.close();
    })
}

impl<'a> Painter<'a> {
    /// A rounded outline of `width` lit from the point (`lx`, `ly`) (Apple's Liquid Glass: the highlight moves with the light):
    /// `stops` are (position 0..1, color), 0 the side facing it, 1 the far side. The outline is built once per size and cached.
    pub fn stroke_rounded_lit_from(&self, r: Rect, radius: f32, width: f32, stops: &[(f32, Color)], lx: f32, ly: f32) {
        self.stroke_rounded_lit_dir(r, radius, width, stops, true, Some((lx, ly)));
    }

    /// The same light, laid so that it is brightest at the top left and the bottom right corners and darkest at the
    /// other two (whatever the shape's size): `stops` 0 is the top left corner, 0.5 the top right and bottom left, 1 the
    /// bottom right.
    pub fn stroke_rounded_lit_corners(&self, r: Rect, radius: f32, width: f32, stops: &[(f32, Color)]) {
        self.stroke_rounded_lit_dir(r, radius, width, stops, true, None);
    }

    fn stroke_rounded_lit_dir(
        &self,
        r: Rect,
        radius: f32,
        width: f32,
        stops: &[(f32, Color)],
        corners: bool,
        from: Option<(f32, f32)>,
    ) {
        // (Settings -> "Glass: rim glow": where the outline is light, a faint glow into the glass; a dark line has none)
        if RIM_GLOW.load(std::sync::atomic::Ordering::Relaxed) {
            let lum = |c: &Color| c.a * (0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b);
            let top = stops.iter().map(|(_, c)| lum(c)).fold(0.0f32, f32::max);
            if top > 0.01 {
                let mut light = [(0.0f32, 0.0f32); 8];
                let n = stops.len().min(8);
                for (l, (t, c)) in light.iter_mut().zip(stops) {
                    *l = (*t, lum(c) / top);
                }
                self.rim_glow(r, radius, &light[..n], corners, from, 1.0);
            }
        }
        self.stroke_lit_raw(r, radius, width, stops, corners, from);
    }

    /// The lit outline itself (see `stroke_rounded_lit_from`).
    fn stroke_lit_raw(
        &self,
        r: Rect,
        radius: f32,
        width: f32,
        stops: &[(f32, Color)],
        corners: bool,
        from: Option<(f32, f32)>,
    ) {
        if self.alpha <= 0.001 || r.w <= 0.0 || r.h <= 0.0 || stops.len() < 2 {
            return;
        }
        // p564: thinner: about half as wide, its outer edge where it was (callers set it in by half its width)
        let nw = rim_w(width);
        let d = (width - nw) * 0.5;
        let (r, radius, width) = (r.expand(d), radius + d, nw);
        let Some(dc1) = &self.dc1 else { return };
        let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
        let key: RKey = (if self.smooth { self.smooth_kind(19) } else { 9 }, q(r.w), q(r.h), q(rad), q(width));
        // p571: the light fades out sooner along each side (Apple's): the lit ends of the outline are drawn about a
        // quarter shorter, the dim middle longer, the corners as bright as before
        // (p573: the light on the rims ends sooner: the lit ends are about half as long again)
        const AT: [f32; 9] = [0.0, 0.08, 0.2, 0.36, 0.5, 0.64, 0.8, 0.92, 1.0];
        let src = &stops[..stops.len().min(8)];
        // p583: the lit ends shorter again, so the light fades out sooner round the corners (a circle as it was)
        let circle = (r.w - r.h).abs() < 1.0 && rad >= r.w.min(r.h) * 0.5 - 1.0;
        let ex = if circle { 0.5 } else { 0.33 };
        let warp = |t: f32| {
            if t < 0.5 {
                0.5 * (2.0 * t).powf(ex)
            } else {
                1.0 - 0.5 * (2.0 * (1.0 - t)).powf(ex)
            }
        };
        let color_at = |t: f32| -> Color {
            let first = src[0];
            if t <= first.0 {
                return first.1;
            }
            for w in src.windows(2) {
                let ((t0, c0), (t1, c1)) = (w[0], w[1]);
                if t <= t1 {
                    return if t1 - t0 > 1e-5 { c0.lerp(c1, (t - t0) / (t1 - t0)) } else { c1 };
                }
            }
            src[src.len() - 1].1
        };
        let mut buf = [D2D1_GRADIENT_STOP::default(); 9];
        for (slot, &pos) in buf.iter_mut().zip(AT.iter()) {
            *slot = D2D1_GRADIENT_STOP { position: pos, color: d2c(color_at(warp(pos)).alpha(self.alpha)) };
        }
        // (corners: across the other diagonal, so the top right and bottom left corners are both half way)
        let end = if corners {
            let k = 2.0 * r.w * r.h / (r.w * r.w + r.h * r.h).max(0.01);
            v2(r.h * k, r.w * k)
        } else {
            v2(r.w, r.h)
        };
        // (from a point: along the line from it through the middle, across the whole shape)
        let (start, end) = match from {
            Some((lx, ly)) if ((lx - r.cx()).powi(2) + (ly - r.cy()).powi(2)) > 1.0 => {
                let (dx, dy) = (r.cx() - lx, r.cy() - ly);
                let l = (dx * dx + dy * dy).sqrt();
                let (ux, uy) = (dx / l, dy / l);
                let half = (ux.abs() * r.w + uy.abs() * r.h) * 0.5;
                (v2(r.w * 0.5 - ux * half, r.h * 0.5 - uy * half), v2(r.w * 0.5 + ux * half, r.h * 0.5 + uy * half))
            }
            _ => (v2(0.0, 0.0), end),
        };
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: start, endPoint: end };
        let frame = self.res.frame;
        let tag = self.smooth_tag();
        let mut cache = self.res.realizations.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(e) = cache.entry((key, tag)) {
            let Some(g) = self.path(|b| {
                let (w, ht, rd, h) = (uq(key.1), uq(key.2), uq(key.3), uq(key.4) * 0.5);
                let local = Rect::new(0.0, 0.0, w, ht);
                // (Apple's smooth corners when the painter draws them, so the light lies exactly on the glass's edge)
                if key.0 != 9 {
                    b.smooth_rounded_rect(local.expand(h), rd + h);
                } else {
                    b.rounded_rect(local.expand(h), rd + h, true);
                }
                let inner = local.inset(h);
                if inner.w > 0.0 && inner.h > 0.0 {
                    if key.0 != 9 {
                        b.smooth_rounded_rect_ccw(inner, (rd - h).max(0.0));
                    } else {
                        b.rounded_rect(inner, (rd - h).max(0.0), false);
                    }
                }
            }) else {
                return;
            };
            let tol = D2D1_DEFAULT_FLATTENING_TOLERANCE / self.scale.max(1.0);
            let Ok(real) = (unsafe { dc1.CreateFilledGeometryRealization(&g, tol) }) else { return };
            e.insert((real, frame));
        }
        let entry = cache.get_mut(&(key, tag)).unwrap();
        entry.1 = frame;
        // (p593: centred on the real box, as `fill_rounded`)
        let at = Matrix3x2::translation(r.x + (r.w - uq(key.1)) * 0.5, r.y + (r.h - uq(key.2)) * 0.5)
            * self.local
            * self.base;
        let restore = self.local * self.base;
        unsafe {
            let light = |stops: &[D2D1_GRADIENT_STOP], props: &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES| {
                let c = ID2D1RenderTarget::CreateGradientStopCollection(
                    &self.dc,
                    stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                );
                c.and_then(|c| self.dc.CreateLinearGradientBrush(props, None, &c))
            };
            self.dc.SetTransform(&at);
            if ROUND_LIGHT.with(|c| c.get()) {
                // p616: each lit end has a short brush of its own (one over all of a tall piece of glass is too coarse for its corners);
                // p625: Apple's light round the corner, and under both the even line that is all along the edge, if it has one
                let even = color_at(0.5);
                let len = ((end.X - start.X).powi(2) + (end.Y - start.Y).powi(2)).sqrt().max(0.01);
                let f = ((rad + width * 0.5) / len).clamp(0.001, 1.0);
                for (from, to, c) in [(start, end, color_at(0.0)), (end, start, color_at(1.0))] {
                    let to = v2(from.X + (to.X - from.X) * f, from.Y + (to.Y - from.Y) * f);
                    let mut stops = [D2D1_GRADIENT_STOP::default(); 7];
                    for (slot, (down, k)) in stops.iter_mut().zip(LIGHT_DOWN) {
                        let c = c.with_a((c.a - even.a).max(0.0) * k * self.alpha);
                        *slot = D2D1_GRADIENT_STOP { position: down, color: d2c(c) };
                    }
                    if let Ok(b) =
                        light(&stops, &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: from, endPoint: to })
                    {
                        dc1.DrawGeometryRealization(&entry.0, &b);
                    }
                }
                if even.a > 0.002 {
                    if let Ok(b) = self.dc.CreateSolidColorBrush(&d2c(even.alpha(self.alpha)), None) {
                        dc1.DrawGeometryRealization(&entry.0, &b);
                    }
                }
            } else if let Ok(b) = light(&buf, &props) {
                dc1.DrawGeometryRealization(&entry.0, &b);
            }
            self.dc.SetTransform(&restore);
        }
    }
}

/// The glass rims kept (see `Painter::glass_rim`): by corner, the picture, its size, its middle, how far it reaches
/// outside the shape and when last used.
type BevelShape = (u32, u32, u32, u32, u32);
type BevelPic = std::rc::Rc<(usize, usize, usize, Vec<u32>)>;
/// (p627: a shape, and the colours it is in, see `rim_colours`)
type BevelCache = HashMap<(BevelShape, u32), (ID2D1Bitmap1, usize, usize, usize, u64)>;

/// One glass rim, worked out pixel by pixel (Apple's Liquid Glass edge): a rounded rectangle's corner and a little of its
/// straight edges, `n` x `n` premultiplied BGRA, made to be stretched over any size (nine pieces: the corners as they
/// are, the middle row and column stretched). The edge is lit as Apple's is (measured from its Control Center): a line
/// of light about one px wide right at the edge, bright where it faces the light (`lx`, `ly`: toward it) and where it
/// faces away, and a dark one as wide down the sides (p609). The light is mostly
/// added to what is behind rather than laid over it, so it takes on its colour. It reaches `o` px outside the shape (returned).
/// `rad` the corner's radius, `p` how far along each edge the corner's curve reaches and `sm` its smoothing (Apple's
/// continuous corners, as `smooth_rounded_rect` makes them; 0 a plain round corner), all in device px; `px1` one
/// logical px in device px.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn bevel_pixels(
    rad: f32,
    p: f32,
    sm: f32,
    band: f32,
    px1: f32,
    lx: f32,
    ly: f32,
    round: bool,
    fx: f32,
    fy: f32,
) -> (usize, usize, usize, Vec<u32>) {
    bevel_of(rad, (p, p), (sm, sm), band, px1, lx, ly, round, fx, fy)
}

/// p627: the same with a corner that reaches further along the one edge than along the other: (along the top, down the side), see
/// `pill_edge`.
pub(crate) fn bevel_of(
    rad: f32,
    (px, py): (f32, f32),
    (sx, sy): (f32, f32),
    band: f32,
    px1: f32,
    lx: f32,
    ly: f32,
    _round: bool,
    fx: f32,
    fy: f32,
) -> (usize, usize, usize, Vec<u32>) {
    // (p606: light glass, as a light alert's card)
    let pale = PALE_RIMS.with(|c| c.get());
    // (p625: over something very dark)
    let deep = DEEP_RIMS.with(|c| c.get());
    let sides = SIDE_RIMS.with(|c| c.get());
    // (p633: a panel's rim)
    let panel = EDGE_NOW.with(|c| c.get()).checked_sub(1).map(|i| &EDGES[i]);
    // -- the corner's outline, as smooth_rounded_rect draws it, in the corner's own frame: the corner at (0, 0), the
    // top edge along +x and the left edge along +y; the glass is at +x, +y
    let p = px.max(py);
    let far = p + band + 4.0 * px1 + 8.0;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(160);
    pts.push((far, 0.0));
    let cubic = |pts: &mut Vec<(f32, f32)>, [p0, p1, p2, p3]: [(f32, f32); 4]| {
        // (p579: finely, so the outline's direction turns smoothly)
        for i in 1..=48 {
            let t = i as f32 / 48.0;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            pts.push((w0 * p0.0 + w1 * p1.0 + w2 * p2.0 + w3 * p3.0, w0 * p0.1 + w1 * p1.1 + w2 * p2.1 + w3 * p3.1));
        }
    };
    let along = corner_half(rad, sx.clamp(0.0, 1.0), px);
    let down = corner_half(rad, sy.clamp(0.0, 1.0), py).map(|(u, v)| (v, u));
    let (e1, e2) = (along[3], down[3]);
    pts.push(along[0]);
    cubic(&mut pts, along);
    if sx + sy < 1.998 {
        // the round part, about the centre (rad, rad)
        // (the short way round, from the top edge's side to the left edge's)
        let a0 = (e1.1 - rad).atan2(e1.0 - rad);
        let a1 = (e2.1 - rad).atan2(e2.0 - rad);
        let mut da = a1 - a0;
        while da > std::f32::consts::PI {
            da -= std::f32::consts::TAU;
        }
        while da < -std::f32::consts::PI {
            da += std::f32::consts::TAU;
        }
        let a1 = a0 + da;
        for i in 1..=48 {
            let t = a0 + (a1 - a0) * i as f32 / 48.0;
            pts.push((rad + rad * t.cos(), rad + rad * t.sin()));
        }
    }
    cubic(&mut pts, [down[3], down[2], down[1], down[0]]);
    pts.push((0.0, far));
    // (p594: points that repeat (a capsule's corner curves have no length) are dropped: a piece of no length has no
    // direction, and the light worked out from it went dark there)
    pts.dedup_by(|q, k| (q.0 - k.0).abs() < 1e-4 && (q.1 - k.1).abs() < 1e-4);
    // -- the picture: the corner, plus one straight row and column, plus the other three corners mirrored
    // (the picture reaches `o` px outside the shape too, so the edge's line is smooth there)
    let o = (1.6 * px1).ceil() as usize;
    let of = o as f32;
    let cpx = (p.max(band + 3.0 * px1).ceil() as usize) + 2 + o;
    let n = 2 * cpx + 1;
    let ln = (lx * lx + ly * ly).sqrt().max(1e-4);
    let (lx, ly) = (lx / ln, ly / ln);
    // p628: how far into the glass anything of the rim still shows (the glow's end, and the two lines)
    let lines = if pale { 2.0 } else { px1.max(1.0) + (RIM_WIDE * px1).max(1.0) };
    let reach_out = if let Some(e) = panel {
        (if e.glow.1 > 0.0 { GLOW_FALL.2 } else { 1.5 }) * px1 + 1.0
    } else {
        (band + 2.5 * px1).max(lines + 1.5)
    };
    // the distance to the outline and its outward direction are worked out for one corner only (the others are
    // its mirror images): (signed distance, x, y of the direction)
    // p579: the outline's outward direction at each of its points (the mean of the two pieces either side), so the
    // light along a curve is worked out from a direction that turns smoothly, not piece by piece (it changed in steps
    // round the corners, and the line looked uneven there)
    let seg_n = |i: usize| {
        let (dx, dy) = (pts[i + 1].0 - pts[i].0, pts[i + 1].1 - pts[i].1);
        let l = (dx * dx + dy * dy).sqrt().max(1e-6);
        // (the glass is on the side (dy, -dx): outward is the other way)
        (-dy / l, dx / l)
    };
    let vn: Vec<(f32, f32)> = (0..pts.len())
        .map(|i| {
            let a = if i > 0 { seg_n(i - 1) } else { seg_n(0) };
            let b = if i + 1 < pts.len() { seg_n(i) } else { seg_n(pts.len() - 2) };
            let (x, y) = (a.0 + b.0, a.1 + b.1);
            let l = (x * x + y * y).sqrt().max(1e-6);
            (x / l, y / l)
        })
        .collect();
    let qn = cpx + 1;
    let mut quad = vec![(f32::MIN, 0.0f32, 0.0f32, 0.0f32); qn * qn];
    // p628: the outline's pieces: where each starts, its way, and one over its length squared
    let segs: Vec<[f32; 5]> = pts
        .windows(2)
        .map(|w| {
            let (dx, dy) = (w[1].0 - w[0].0, w[1].1 - w[0].1);
            [w[0].0, w[0].1, dx, dy, 1.0 / (dx * dx + dy * dy).max(1e-9)]
        })
        .collect();
    // p628: every eighth point of the curve: the nearest of those says where on the outline the nearest piece is, so a pixel is held
    // against about twenty pieces, not against all hundred and fifty (a new shape took 3 to 14 ms, so a panel that grew, which needs new
    // ones for every picture, was drawn late); and how far apart they are at most
    let some: Vec<usize> = (1..segs.len()).step_by(8).chain([segs.len() - 1]).collect();
    let apart = some
        .windows(2)
        .map(|w| segs[w[0]..w[1]].iter().map(|s| (s[2] * s[2] + s[3] * s[3]).sqrt()).sum::<f32>())
        .fold(0.0f32, f32::max);
    for qy in 0..qn {
        // (p593: the edge `fx`, `fy` px in from the picture's pixel grid, where it really falls)
        let cy = qy as f32 + 0.5 - of - fy;
        let mut next = 0;
        while next < qn {
            let qx = next;
            next += 1;
            let cx = qx as f32 + 0.5 - of - fx;
            // (deep inside along a straight edge: nothing to draw)
            if cx >= p && cy >= p && cx.min(cy) > reach_out {
                continue;
            }
            let (mut near, mut at) = (f32::MAX, 1usize);
            for i in &some {
                let s = &segs[*i];
                let dd = (cx - s[0]) * (cx - s[0]) + (cy - s[1]) * (cy - s[1]);
                if dd < near {
                    (near, at) = (dd, *i);
                }
            }
            // (nor anywhere else so far in: and so many pixels on there is still nothing, for no pixel is
            // nearer to the outline than the one before it by more than one; the two straight ends count from their own lines)
            let near = near.sqrt() - apart * 0.5;
            let past = if cx.min(cy) > 0.0 { near.min(cx.min(cy)) - reach_out } else { 0.0 };
            if past > 0.0 {
                next += past as usize;
                continue;
            }
            let (mut best, mut hit) = (f32::MAX, (0usize, 0.0f32));
            let mut hold = |k: usize| {
                let s = &segs[k];
                let t = (((cx - s[0]) * s[2] + (cy - s[1]) * s[3]) * s[4]).clamp(0.0, 1.0);
                let (ex, ey) = (cx - s[0] - s[2] * t, cy - s[1] - s[3] * t);
                let dd = ex * ex + ey * ey;
                if dd < best {
                    (best, hit) = (dd, (k, t));
                }
            };
            hold(0);
            (at.saturating_sub(9).max(1)..(at + 9).min(segs.len() - 1)).for_each(&mut hold);
            hold(segs.len() - 1);
            let (k, t) = hit;
            let s = &segs[k];
            let (qx2, qy2) = (s[0] + s[2] * t, s[1] + s[3] * t);
            // (p627: how far the outline there has bent away from the straight edge it comes from)
            let bent = qx2.min(qy2).max(0.0) / px1;
            // the glass is on the side (dy, -dx) of the outline's direction
            let inside = (cx - qx2) * s[3] - (cy - qy2) * s[2] >= 0.0;
            let (n0, n1) = (vn[k], vn[k + 1]);
            let (x, y) = (n0.0 + (n1.0 - n0.0) * t, n0.1 + (n1.1 - n0.1) * t);
            let l = (x * x + y * y).sqrt().max(1e-6);
            let sn = (x / l, y / l);
            let dist = best.sqrt();
            let sd = if inside { dist } else { -dist };
            // the edge's outward direction there
            quad[qy * qn + qx] = (sd, sn.0, sn.1, bent);
        }
    }
    let mut out = vec![0u32; n * n];
    // p628: with the light from straight above, all four corners are mirror images of the first
    let even = lx.abs() < 1e-3 || ly.abs() < 1e-3;
    let worked = if even { cpx + 1 } else { n };
    // (p633: a panel's foot is not quite its top)
    let down = if panel.is_some() { n } else { worked };
    for yy in 0..down {
        let (qy, fy) = if yy < cpx {
            (yy, 1.0)
        } else if yy > cpx {
            (n - 1 - yy, -1.0)
        } else {
            (cpx, 1.0)
        };
        for xx in 0..worked {
            let (qx, fx) = if xx < cpx {
                (xx, 1.0)
            } else if xx > cpx {
                (n - 1 - xx, -1.0)
            } else {
                (cpx, 1.0)
            };
            let (sd, nx, ny, bent) = quad[qy * qn + qx];
            if sd < -of || sd > reach_out {
                continue;
            }
            let cov = (sd + 0.5).clamp(0.0, 1.0);
            // (turned back for a mirrored corner)
            let (nx, ny) = (nx * fx, ny * fy);
            if let Some(e) = panel {
                // p633: how much of the pixel each part of the rim covers (8 x 8 points): three half points inside the edge, the dark one of the
                // sides, and the hairline outside
                let half = 0.5 * px1;
                let hair = half.max(1.0);
                let (mut line, mut dark, mut out_by) = (0.0f32, 0.0f32, 0.0f32);
                for sy in 0..8 {
                    let oy = (sy as f32 + 0.5) / 8.0 - 0.5;
                    for sx in 0..8 {
                        let ox = (sx as f32 + 0.5) / 8.0 - 0.5;
                        let t = sd - (ox * nx + oy * ny);
                        if t < 0.0 {
                            out_by += if t >= -hair { 1.0 / 64.0 } else { 0.0 };
                            continue;
                        }
                        line += match t / half {
                            h if h < 1.0 => 1.0 / 64.0,
                            h if h < 2.0 => e.fall[0] / 64.0,
                            h if h < 3.0 => e.fall[1] / 64.0,
                            _ => 0.0,
                        };
                        dark += if t < hair { 1.0 / 64.0 } else { 0.0 };
                    }
                }
                let lit = line * e.lit(ny);
                // (the glow lies inside the line, lit where that is)
                let (at, near) = (sd / px1, if ny < 0.0 { e.glow.0 / e.top } else { e.glow.1 / e.foot });
                let glow = if near > 0.0 && at > 1.0 {
                    let end = ((GLOW_FALL.2 - at) / 2.0).clamp(0.0, 1.0);
                    near * (e.lit(ny) - e.side).max(0.0) * (-(at - GLOW_FALL.0) / GLOW_FALL.1).exp() * end
                } else {
                    0.0
                };
                let lit = lit.max(glow).clamp(0.0, 1.0);
                // (p635: a window's buttons: where a pixel is more than Apple's half point, the line is so much the fainter)
                let out_by = if e.beside > 0.0 && e.glow.0 == 0.0 { out_by * (half / hair).min(1.0) } else { out_by };
                let shade = (dark * e.shade + out_by * e.beside) * rim_shade(nx.abs().min(1.0)) + out_by * e.hair;
                let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                out[yy * n + xx] = (to8(shade + if e.paint { lit } else { 0.0 }) << 24) | (to8(lit) * 0x01_01_01);
                continue;
            }
            let f = nx * lx + ny * ly;
            // p609: lines exactly one pixel of the screen wide, just inside the edge. Each pixel takes the share of the line it
            // covers (8 x 8 points), so it never breaks up into beads on a curve.
            // p623: Apple's rim: see `rim_lit` and `rim_shade` (before, the light ended with a gap to the dark line, and that one had
            // a glow)
            // p627: and a line one point wide, as Apple's: one pixel at 100 %, two at 200 %, between them the pixel at the edge and a share
            // of the next. (The grey one of light glass stays a pixel.)
            let w = if pale { 1.0 } else { px1.max(1.0) };
            // (both lines are strongest in their middle and half as strong at their edges, as Apple's: no hard hairline)
            // (the dark line is dark in its middle and half so at its sides; p633: the light is all there at the edge, and half of it right behind)
            let (soft, lw) = if pale { (true, w) } else { (false, (RIM_WIDE * px1).max(1.0)) };
            let bell = |t: f32| if soft { 1.0 } else { 1.0 - 0.5 * (2.0 * t / w - 1.0).powi(2) };
            let peak = |t: f32| match t / (RIM_STEP.0 * px1.max(1.0)) {
                h if soft || h < 1.0 => 1.0,
                h if h < 2.0 => RIM_STEP.1,
                _ => 0.0,
            };
            let ease = |t: f32| {
                let t = t.clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let u = f.abs().min(1.0);
            let v = (1.0 - u * u).max(0.0).sqrt();
            // (p634: the dark line lies outside the edge, a pixel of the screen wide at least; where that is more than Apple's half point, so
            // much the fainter)
            let past = if pale || deep { 0.0 } else { (RIM_OUT * px1).max(1.0) };
            let thin = if past > 0.0 { (RIM_OUT * px1 / past).min(1.0) } else { 1.0 };
            let (mut line, mut outer) = (0.0f32, 0.0f32);
            if sd > -past - 1.0 && sd < w + lw + 1.5 {
                for sy in 0..8 {
                    let oy = (sy as f32 + 0.5) / 8.0 - 0.5;
                    for sx in 0..8 {
                        let ox = (sx as f32 + 0.5) / 8.0 - 0.5;
                        let t = sd - (ox * nx + oy * ny);
                        if (0.0..lw).contains(&t) {
                            line += peak(t) / 64.0;
                        }
                        if past > 0.0 && (-past..0.0).contains(&t) {
                            outer += thin / 64.0;
                        } else if past <= 0.0 && (0.0..w).contains(&t) {
                            outer += bell(t) / 64.0;
                        }
                    }
                }
            }
            // (how far into the glass from the line's inner side, in dips; nothing of the light is left where the picture ends)
            let t = ((sd - lw) / px1).max(0.0);
            // (p627: brightest in the middle of its length, where the edge is flat)
            let flat = rim_flat(u, bent);
            let left = if sd > 0.0 { (1.0 - line) * cov * (1.0 - sd / (band + 2.5 * px1)).max(0.0) } else { 0.0 };
            let (lit, shade) = if pale {
                // light glass: a thin grey line all the way round, darker at the sides, and just inside it white light along the
                // top and the foot
                // (measured: 14 of 255 brighter right at the line, 9 for the next three dips, then slowly nothing)
                let white = 0.55 * (-t / 1.0).exp() * u.powi(8) + 0.56 * (-t / 6.0).exp() * rim_lit(u) * flat;
                (if sides == 2 { 0.0 } else { white * (1.0 - outer) * left }, outer * pale_line(v))
            } else {
                let lit = if sides == 2 {
                    0.0
                } else {
                    // (the glow is under the line too, from the light's own edge on; all of it is gone where the picture ends)
                    let end = band + 2.5 * px1;
                    let fade = ease((end - sd) / (0.5 * end));
                    let from = (sd + 0.5).clamp(0.0, 1.0) * cov;
                    let glow = rim_halo(t, u) * from * fade;
                    // (the glow, further in, is less the brighter for it)
                    rim_lit(u) * (RIM_LINE * line * flat + glow * (1.0 + 0.6 * (flat - 1.0)))
                };
                match (sides > 0, deep) {
                    (true, true) => (lit + outer * DEEP_SIDE * rim_shade(v), 0.0),
                    (true, false) => (lit, outer * RIM_SHADE * rim_shade(v)),
                    _ => (lit, 0.0),
                }
            };
            // the light is added to what is behind, so it takes on its colour (on light glass it is plain white: there is no room to
            // add any)
            let aw = lit.clamp(0.0, 1.0);
            let at = if pale { aw } else { aw * PAINTED };
            // (the dark line: only its black shows)
            let at = at + shade * (1.0 - at);
            let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            // (plain white light, as Apple's)
            out[yy * n + xx] = (to8(at) << 24) | (to8(aw) * 0x01_01_01);
        }
    }
    if even {
        for yy in 0..down {
            let row = &mut out[yy * n..(yy + 1) * n];
            for xx in worked..n {
                row[xx] = row[n - 1 - xx];
            }
        }
        for yy in down..n {
            out.copy_within((n - 1 - yy) * n..(n - yy) * n, yy * n);
        }
    }
    (n, cpx, o, out)
}

/// p583: the Siri window's chat cards keep 582's rim (lit as Apple's icons: the light along the top and bottom edges,
/// running on round the corners and fading down the sides, with a soft glow inside), worked out as below.
///
/// One glass rim, worked out pixel by pixel (Apple's Liquid Glass edge): a rounded rectangle's corner and a little of its
/// straight edges, `n` x `n` premultiplied BGRA, made to be stretched over any size (nine pieces: the corners as they
/// are, the middle row and column stretched). The edge is lit as Apple's is (measured from its Control Center): a line
/// of light about one px wide right at the edge, bright where it faces the light (`lx`, `ly`: toward it) and where it
/// faces away, a soft glow inside it, and a faint dark line where the light does not reach. The light is mostly added to what is
/// behind rather than laid over it, so it takes on its colour. It reaches `o` px outside the shape (returned).
/// `rad` the corner's radius, `p` how far along each edge the corner's curve reaches and `sm` its smoothing (Apple's
/// continuous corners, as `smooth_rounded_rect` makes them; 0 a plain round corner), all in device px; `px1` one
/// logical px in device px.
pub(crate) fn bevel_pixels_icon(
    rad: f32,
    p: f32,
    sm: f32,
    band: f32,
    px1: f32,
    lx: f32,
    ly: f32,
    round: bool,
    fx: f32,
    fy: f32,
) -> (usize, usize, usize, Vec<u32>) {
    // (p568: the Control Center's rim as it was before 564)
    let full = full_rims();
    // -- the corner's outline, as smooth_rounded_rect draws it, in the corner's own frame: the corner at (0, 0), the
    // top edge along +x and the left edge along +y; the glass is at +x, +y
    let s = sm.clamp(0.0, 1.0);
    let arc = 90.0 * (1.0 - s);
    let arc_len = (arc * 0.5f32).to_radians().sin() * rad * std::f32::consts::SQRT_2;
    let alpha = (90.0 - arc) * 0.5;
    let p34 = rad * (alpha * 0.5f32).to_radians().tan();
    let beta = 45.0 * s;
    let c = p34 * beta.to_radians().cos();
    let d = c * beta.to_radians().tan();
    let b = ((p - arc_len - c - d) / 3.0).max(0.0);
    let a = 2.0 * b;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(80);
    // p582: room for the light's tail: it runs on round the corner and a little way along the next edge (a corner's
    // curve is never longer than 1.6 times its reach)
    let far = if round { p + band + 4.0 * px1 + 8.0 } else { p + 1.6 * p * 0.7 + band + 4.0 * px1 + 8.0 };
    pts.push((far, 0.0));
    let cubic = |pts: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)| {
        // (p579: finely, so the outline's direction turns smoothly)
        for i in 1..=48 {
            let t = i as f32 / 48.0;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            pts.push((w0 * p0.0 + w1 * p1.0 + w2 * p2.0 + w3 * p3.0, w0 * p0.1 + w1 * p1.1 + w2 * p2.1 + w3 * p3.1));
        }
    };
    let e1 = (p - a - b - c, d);
    let e2 = (d, p - a - b - c);
    pts.push((p, 0.0));
    cubic(&mut pts, (p, 0.0), (p - a, 0.0), (p - a - b, 0.0), e1);
    if s < 0.999 {
        // the round part, about the centre (rad, rad)
        // (the short way round, from the top edge's side to the left edge's)
        let a0 = (e1.1 - rad).atan2(e1.0 - rad);
        let a1 = (e2.1 - rad).atan2(e2.0 - rad);
        let mut da = a1 - a0;
        while da > std::f32::consts::PI {
            da -= std::f32::consts::TAU;
        }
        while da < -std::f32::consts::PI {
            da += std::f32::consts::TAU;
        }
        let a1 = a0 + da;
        for i in 1..=48 {
            let t = a0 + (a1 - a0) * i as f32 / 48.0;
            pts.push((rad + rad * t.cos(), rad + rad * t.sin()));
        }
    }
    cubic(&mut pts, e2, (0.0, p - a - b), (0.0, p - a), (0.0, p));
    pts.push((0.0, far));
    // (p594: points that repeat (a capsule's corner curves have no length) are dropped: a piece of no length has no
    // direction, and the light worked out from it went dark there)
    pts.dedup_by(|q, k| (q.0 - k.0).abs() < 1e-4 && (q.1 - k.1).abs() < 1e-4);
    // -- the picture: the corner, plus one straight row and column, plus the other three corners mirrored
    // (the picture reaches `o` px outside the shape too, so the edge's line is smooth there)
    let o = (1.6 * px1).ceil() as usize;
    let of = o as f32;
    // p582: how far along the outline each point is: from the end of the top edge's straight part (`s0`) round the curve
    // to the start of the left edge's (`s1`); the light is measured along it (Apple's icons, looked at closely: full
    // along a lit edge, softening a little before the corner, about 40 % half way round it, a little where the next
    // edge begins, gone soon after)
    let mut cum = vec![0.0f32; pts.len()];
    for i in 1..pts.len() {
        cum[i] = cum[i - 1] + ((pts[i].0 - pts[i - 1].0).powi(2) + (pts[i].1 - pts[i - 1].1).powi(2)).sqrt();
    }
    let (s0, s1) = (cum[1], cum[pts.len() - 2]);
    let lc = (s1 - s0).max(1.0);
    let tail = if round { 0.0 } else { 0.35 * lc };
    let cpx = ((p + tail).max(band + 3.0 * px1).ceil() as usize) + 2 + o;
    let n = 2 * cpx + 1;
    let ln = (lx * lx + ly * ly).sqrt().max(1e-4);
    let (lx, ly) = (lx / ln, ly / ln);
    let line_w = 0.90 * px1;
    let dark_at = band + 1.5 * px1;
    let dark_w = 2.4 * px1;
    // the distance to the outline and its outward direction are worked out for one corner only (the others are
    // its mirror images): (signed distance, x, y of the direction)
    // p579: the outline's outward direction at each of its points (the mean of the two pieces either side), so the
    // light along a curve is worked out from a direction that turns smoothly, not piece by piece (it changed in steps
    // round the corners, and the line looked uneven there)
    let seg_n = |i: usize| {
        let (dx, dy) = (pts[i + 1].0 - pts[i].0, pts[i + 1].1 - pts[i].1);
        let l = (dx * dx + dy * dy).sqrt().max(1e-6);
        // (the glass is on the side (dy, -dx): outward is the other way)
        (-dy / l, dx / l)
    };
    let vn: Vec<(f32, f32)> = (0..pts.len())
        .map(|i| {
            let a = if i > 0 { seg_n(i - 1) } else { seg_n(0) };
            let b = if i + 1 < pts.len() { seg_n(i) } else { seg_n(pts.len() - 2) };
            let (x, y) = (a.0 + b.0, a.1 + b.1);
            let l = (x * x + y * y).sqrt().max(1e-6);
            (x / l, y / l)
        })
        .collect();
    let qn = cpx + 1;
    let mut quad = vec![(f32::MIN, 0.0f32, 0.0f32, 0.0f32); qn * qn];
    let reach_out = dark_at + 3.0 * dark_w;
    for qy in 0..qn {
        // (p593: the edge `fx`, `fy` px in from the picture's pixel grid, where it really falls)
        let cy = qy as f32 + 0.5 - of - fy;
        for qx in 0..qn {
            let cx = qx as f32 + 0.5 - of - fx;
            // (deep inside along a straight edge: nothing to draw)
            if cx >= p && cy >= p && cx.min(cy) > reach_out {
                continue;
            }
            let (mut best, mut inside) = (f32::MAX, true);
            let mut sn = (-0.7071f32, -0.7071f32);
            let mut sa = 0.0f32;
            for (k, w) in pts.windows(2).enumerate() {
                let (x0, y0) = w[0];
                let (dx, dy) = (w[1].0 - x0, w[1].1 - y0);
                let l2 = (dx * dx + dy * dy).max(1e-9);
                let t = (((cx - x0) * dx + (cy - y0) * dy) / l2).clamp(0.0, 1.0);
                let (qx2, qy2) = (x0 + dx * t, y0 + dy * t);
                let dd = (cx - qx2) * (cx - qx2) + (cy - qy2) * (cy - qy2);
                if dd < best {
                    best = dd;
                    // the glass is on the side (dy, -dx) of the outline's direction
                    inside = (cx - qx2) * dy - (cy - qy2) * dx >= 0.0;
                    let (n0, n1) = (vn[k], vn[k + 1]);
                    let (x, y) = (n0.0 + (n1.0 - n0.0) * t, n0.1 + (n1.1 - n0.1) * t);
                    let l = (x * x + y * y).sqrt().max(1e-6);
                    sn = (x / l, y / l);
                    sa = cum[k] + (cum[k + 1] - cum[k]) * t;
                }
            }
            let dist = best.sqrt();
            let sd = if inside { dist } else { -dist };
            // the edge's outward direction there
            quad[qy * qn + qx] = (sd, sn.0, sn.1, sa);
        }
    }
    let mut out = vec![0u32; n * n];
    for yy in 0..n {
        let (qy, fy) = if yy < cpx {
            (yy, 1.0)
        } else if yy > cpx {
            (n - 1 - yy, -1.0)
        } else {
            (cpx, 1.0)
        };
        for xx in 0..n {
            let (qx, fx) = if xx < cpx {
                (xx, 1.0)
            } else if xx > cpx {
                (n - 1 - xx, -1.0)
            } else {
                (cpx, 1.0)
            };
            let (sd, nx, ny, sa) = quad[qy * qn + qx];
            if sd < -of || sd > reach_out {
                continue;
            }
            let cov = (sd + 0.5).clamp(0.0, 1.0);
            // (turned back for a mirrored corner)
            let (nx, ny) = (nx * fx, ny * fy);
            let f = nx * lx + ny * ly;
            // p561: one unbroken hairline: a soft line about half a px wide, each pixel taking the share of it that
            // it covers across the edge (so on a curve it never breaks up into dots), lit all the way round and
            // brightest where the edge faces the light (the top left) and on the far side (the bottom right), as on
            // Apple's glass; no dark line
            // (p564: finer, and closer to the very edge; p568: the Control Center's as it was before)
            let (w, c0) = if full { (line_w * 0.47, 0.55 * px1) } else { (line_w * 0.34, 0.40 * px1) };
            // p579: how much of the line falls in this pixel, measured over the whole square pixel (8 x 8 points):
            // a straight edge comes out exactly as before (as thin, as bright), while on a curve the pixels on its
            // diagonal no longer miss the line (taken straight across, it broke into beads round the corners)
            let line = if (sd - c0).abs() > 1.2 + 3.0 * w {
                0.0
            } else {
                let mut acc = 0.0f32;
                for sy in 0..8 {
                    let oy = (sy as f32 + 0.5) / 8.0 - 0.5;
                    for sx in 0..8 {
                        let ox = (sx as f32 + 0.5) / 8.0 - 0.5;
                        let t = (sd - (ox * nx + oy * ny) - c0) / w;
                        acc += (-t * t).exp();
                    }
                }
                // (each point stands for an eighth of the pixel each way, across a line `w` wide)
                (acc / 64.0).min(1.0)
            };
            let din = sd.max(0.0);
            let (fs, bs, lit) = if round {
                // (a round button keeps its rim exactly as it was)
                let fs = f.max(0.0).powi(16);
                let bs = (-f).max(0.0).powi(16);
                let glow = if sd > 0.0 && din < band { (1.0 - din / band).powi(2) * cov } else { 0.0 };
                let gk = if full { 0.015 + 0.05 * fs + 0.07 * bs } else { 0.012 + 0.05 * fs + 0.065 * bs };
                (fs, bs, line * (if full { 0.18 } else { 0.15 } + 0.75 * fs + 0.55 * bs) + glow * gk)
            } else {
                // p582: Apple's icon rims: the edges facing the light (and, fainter, the far side) are lit along their
                // whole length; the light runs on round each corner, fading as it goes, and is gone a little way along
                // the next edge; the edges side-on to the light have none of their own
                let ease = |t: f32| {
                    let t = t.clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                };
                let w_of = |s: f32| {
                    let u = s / lc;
                    if u <= 0.0 {
                        1.0 - 0.15 * ease((u + 0.3) / 0.3)
                    } else {
                        0.85 * (-1.6 * u).exp() * (1.0 - ease((u - 0.7) / 0.6))
                    }
                };
                // (how far round from the top or bottom edge, and from the side)
                let (wh, wv) = (w_of(sa - s0), w_of(s1 - sa));
                // (the top or bottom edge here, and the side: how squarely each faces the light, or away from it)
                let fh = -fy * ly;
                let fv = -fx * lx;
                let face = |c: f32| c.max(0.0).powi(4);
                let (hf, hb, vf, vb) = (face(fh), face(-fh), face(fv), face(-fv));
                let fs = (hf * wh + vf * wv).min(1.0);
                let bs = (hb * wh + vb * wv).min(1.0);
                // a soft glow just inside the lit edges (about 6 px on Apple's icons), as bright as the line there
                let glow = if sd > 0.0 { (-din / (2.6 * px1)).exp() * cov } else { 0.0 };
                let gk = 0.004 + 0.2 * fs + 0.13 * bs;
                // (and the line itself soft on its inner side, about two px wide as Apple's is)
                let soft = if sd > 0.0 { (-((din - 1.3 * px1) / (0.8 * px1)).powi(2)).exp() * cov } else { 0.0 };
                let lit = line * (if full { 0.045 } else { 0.035 } + 0.66 * fs + 0.46 * bs)
                    + glow * gk
                    + soft * (0.2 * fs + 0.13 * bs);
                (fs, bs, lit)
            };
            // colour: a touch cool where it faces the light, a touch warm on the far side
            let wsum = fs + bs + 1e-4;
            let tw = (fs + bs).min(1.0);
            let tint = [(0.95 * fs + 1.0 * bs) / wsum, (0.98 * fs + 0.97 * bs) / wsum, (1.0 * fs + 0.93 * bs) / wsum];
            let col = [1.0 - tw + tw * tint[0], 1.0 - tw + tw * tint[1], 1.0 - tw + tw * tint[2]];
            // the light is mostly added to what is behind (so it takes on its colour), only partly laid over it
            let aw = lit.clamp(0.0, 1.0);
            let at = (aw * 0.38).clamp(0.0, 1.0);
            let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            out[yy * n + xx] = (to8(at) << 24) | (to8(col[0] * aw) << 16) | (to8(col[1] * aw) << 8) | to8(col[2] * aw);
        }
    }
    (n, cpx, o, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// p635: a Mac's eight accents, today's names of the colours the app offered before, and a colour of one's own.
    #[test]
    fn the_accent_is_one_of_apples_or_ones_own() {
        assert_eq!(accent_of("#0A84FF"), Some(0));
        assert_eq!(accent_of("#34C759").map(|i| ACCENTS[i].0), Some("Green"));
        assert_eq!(accent_of("#FF5257").map(|i| ACCENTS[i].0), Some("Red"));
        assert!(accent_of("auto").is_none() && accent_of("#123456").is_none());
        for (i, a) in ACCENTS.iter().enumerate() {
            assert_eq!(accent_of(&format!("#{:06X}", a.1)), Some(i));
            assert_eq!(accent_of(&format!("#{:06X}", a.2)), Some(i));
        }
    }

    /// p633: the panels' rims against Apple's own, read off its pictures at two pixels to the point: how much of full brightness each line of
    /// pixels gets, from the edge inwards (the dock's in seven pictures, the bar's, the results' in three).
    #[test]
    fn the_panels_rims_are_apples() {
        // (which one, the top's first pixels, the foot's, in 255ths)
        let there: [(usize, &[f32], &[f32]); 3] = [
            (1, &[76.0, 43.0, 14.0, 11.0, 8.0, 6.0, 5.0, 4.0], &[79.0, 46.0, 17.0, 13.0, 10.0, 7.0, 6.0, 4.0]),
            (2, &[47.0, 24.0], &[45.0, 22.0]),
            (3, &[32.0, 16.0], &[42.0, 21.0]),
        ];
        for (which, top, foot) in there {
            EDGE_NOW.with(|c| c.set(which));
            SIDE_RIMS.with(|c| c.set(1));
            let (n, mid, o, px) = bevel_of(44.0, (70.0, 70.0), (0.6, 0.6), 12.0, 2.0, 0.0, -1.0, false, 0.0, 0.0);
            EDGE_NOW.with(|c| c.set(0));
            SIDE_RIMS.with(|c| c.set(0));
            let light = |y: usize| (px[y * n + mid] & 255) as f32;
            for (i, v) in top.iter().enumerate() {
                assert!((light(o + i) - v).abs() < 5.0, "{which}, top {i}: {} for {v}", light(o + i));
            }
            for (i, v) in foot.iter().enumerate() {
                let is = light(n - 1 - o - i);
                assert!((is - v).abs() < 5.0, "{which}, foot {i}: {is} for {v}");
            }
            // (nothing outside the glass, and the light is gone in the middle of it and at the sides)
            assert!(light(0) == 0.0 && light(mid) == 0.0);
            assert!(((px[mid * n + o] & 255) as f32) < 8.0);
            // (p634: the dock's dark side line is the pixel just outside, and none of it is along the top; the others have none there)
            let dark = |at: usize| (px[at] >> 24) as f32 / 255.0;
            assert!(
                (dark(mid * n + o - 1) - if which == 1 { 0.61 } else { 0.0 }).abs() < 0.03,
                "{which}: {}",
                dark(mid * n + o - 1)
            );
            assert!(dark((o - 1) * n + mid) < 0.01 && px[mid * n + o - 1] & 0xFF_FF_FF == 0);
        }
    }

    /// p634: the letters the app brings along can be read by Windows, all five weights of them, and a letter size between two that were measured
    /// has a spacing between theirs.
    #[test]
    fn the_apps_own_letters_are_there() {
        unsafe {
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let all = own_letters(&dwrite).expect("the letters");
            let (mut i, mut found, w) = (0u32, BOOL(0), wide(OWN_LETTERS));
            all.FindFamilyName(PCWSTR(w.as_ptr()), &mut i, &mut found).unwrap();
            assert!(found.as_bool());
            // (Windows may add slanted ones of its own making)
            let f = all.GetFontFamily(i).unwrap();
            let real = (0..f.GetFontCount()).filter_map(|k| f.GetFont(k).ok()).filter(|f| f.GetSimulations().0 == 0);
            let mut weights: Vec<i32> = real.map(|f| f.GetWeight().0).collect();
            weights.sort_unstable();
            assert_eq!(weights, [300, 400, 500, 600, 700]);
        }
        assert_eq!((spacing(9.0), spacing(60.0)), (0.0, 0.0));
        assert!(
            (spacing(14.0) + 0.0025).abs() < 1e-5 && spacing(16.0) < spacing(15.0) && spacing(16.0) > spacing(17.0)
        );
    }

    #[test]
    fn only_words_with_no_room_fade_out() {
        // (they fit, or miss by less than a pixel: nothing fades)
        assert!(end_fade(80.0, 100.0, 13.0, false).is_none());
        assert!(end_fade(100.5, 100.0, 13.0, false).is_none());
        for (need, room, size) in
            [(101.0, 100.0, 13.0), (300.0, 100.0, 13.0), (300.0, 12.0, 13.0), (900.0, 400.0, 34.0)]
        {
            let f = end_fade(need, room, size, false).unwrap();
            assert_eq!(f.to, room, "gone exactly at the end of its room");
            // (and never more than its last letters, nor most of a small box)
            assert!(f.from >= room * 0.39 && f.to - f.from <= size * 1.81 && f.from < f.to, "{need} in {room}");
        }
        // (one that hardly misses loses less than one far too long)
        let len = |need| end_fade(need, 100.0, 13.0, false).map(|f| f.to - f.from).unwrap();
        assert!(len(102.0) < len(200.0));
    }

    #[test]
    fn a_list_fades_only_where_there_is_more_of_it() {
        assert_eq!(scroll_fades(200.0, 0.0, 0.0), (0.0, 0.0));
        assert_eq!(scroll_fades(200.0, 0.0, 500.0), (0.0, 22.0));
        assert_eq!(scroll_fades(200.0, 500.0, 0.0), (22.0, 0.0));
        // (as much as is hidden while it starts to move, so nothing jumps; pulled past its ends, nothing)
        assert_eq!(scroll_fades(200.0, 3.0, 497.0), (3.0, 22.0));
        assert_eq!(scroll_fades(200.0, -8.0, 508.0), (0.0, 22.0));
        assert_eq!(scroll_fades(40.0, 90.0, 90.0), (12.0, 12.0));
    }

    /// How black the line down the left and the right side is, half-way down, with the light over there.
    fn sides_of(lx: f32, ly: f32) -> [f32; 2] {
        let (n, mid, o, px) = bevel_pixels(18.0, 18.0, 0.0, 6.0, 1.0, lx, ly, false, 0.0, 0.0);
        let black = |x: usize| {
            let c = px[mid * n + x];
            // (black: covers what is behind, and adds no light)
            ((c >> 24) as f32 - (c & 0xFF) as f32) / 255.0
        };
        // (p634: just outside the edge)
        [black(o - 1), black(n - o)]
    }

    #[test]
    fn the_dark_side_lines_stay_wherever_the_light_is() {
        for v in dark_sides(|| sides_of(0.0, -1.0)) {
            // (p634: half a point of it, `RIM_OUT`: a pixel at 100 % shows so much of it)
            assert!((v - RIM_SHADE * RIM_OUT).abs() < 0.02, "{v}");
        }
        // (glass without them: no dark line)
        assert!(sides_of(0.0, -1.0).iter().all(|v| *v < 0.02));
    }

    /// The rim of a button, a corner of `rad` dips: per degree round from straight up, the most light and the most dark there is
    /// across the edge, and how deep in each lies.
    fn round_the_rim(rad: f32, px1: f32, pale: bool) -> Vec<(f32, f32)> {
        PALE_RIMS.with(|c| c.set(pale));
        let band = 8.5 * px1;
        let (n, _, o, px) = dark_sides(|| bevel_pixels(rad, rad, 0.0, band, px1, 0.0, -1.0, false, 0.0, 0.0));
        PALE_RIMS.with(|c| c.set(false));
        (0..=90)
            .map(|deg| {
                let (s, c) = (deg as f32).to_radians().sin_cos();
                let (mut light, mut dark) = (0.0f32, 0.0f32);
                // (p634: from two pixels outside: the dark line lies there)
                for i in -4..10 {
                    let k = rad - i as f32 * 0.5;
                    let at = |v: f32| (o as f32 + rad - k * v).max(0.0) as usize;
                    let p = px[at(c) * n + at(s)];
                    let l = (p & 0xFF) as f32;
                    light = light.max(l);
                    dark = dark.max((p >> 24) as f32 - if pale { l } else { l * PAINTED });
                }
                (light, dark)
            })
            .collect()
    }

    /// p625: the light goes round every corner as Apple's does, thinner and thinner, and is gone at the side; the dark line the other way
    /// round. Buttons, pills and panels, small and large, at 100 % and at 200 %.
    #[test]
    fn the_light_goes_round_a_corner_as_apples_does() {
        // (measured: how much there is of each, every 15 degrees round from straight up)
        // (p627: all of it only where the edge is flat)
        let light = [1.0, 0.670, 0.488, 0.338, 0.194, 0.102, 0.07];
        for (i, l) in light.iter().enumerate() {
            let (s, c) = (i as f32 * 15.0).to_radians().sin_cos();
            let is = rim_lit(c) * rim_flat(c, 39.0 * (1.0 - c));
            assert!((is - l).abs() < 0.01, "{i}: {is}");
            // (and the outlines that are drawn, not worked out pixel by pixel)
            assert!((LIGHT_DOWN[i].0 - (1.0 - c)).abs() < 0.001 && (LIGHT_DOWN[i].1 - l).abs() < 0.01, "{i}");
            // (neither is ever strong where the other is)
            assert!(rim_lit(c) * rim_shade(s) < 0.10, "{i}");
        }
        for (rad, px1) in [(40.0f32, 1.0f32), (24.0, 1.0), (52.0, 1.5), (40.0, 2.0), (80.0, 2.0)] {
            let v = round_the_rim(rad, px1, false);
            let most = |d: usize, of: fn(&(f32, f32)) -> f32| {
                v[d.saturating_sub(3)..=(d + 3).min(90)].iter().map(of).fold(0.0, f32::max)
            };
            let (top, side) = (v[0].0, v[90].1);
            for (i, l) in light.iter().enumerate() {
                let (is, dark) = (most(i * 15, |p| p.0) / top, most(i * 15, |p| p.1) / side);
                assert!((is - l).abs() < 0.17, "{rad} at {}: {is}, not {l}", i * 15);
                assert!(
                    (dark - rim_shade((i as f32 * 15.0).to_radians().sin())).abs() < 0.17,
                    "{rad} at {}: {dark}",
                    i * 15
                );
            }
        }
    }

    /// p627: words have no dark smudge behind them where they can be read without one, and keep it where they cannot.
    #[test]
    fn words_are_shaded_only_where_they_need_it() {
        let on = |v: f32| {
            set_over(Some([[v; 3]; 3]));
            let k = shade_need();
            set_over(None);
            k
        };
        let white = |v: f32| 1.05 / (((v + 0.055) / 1.055).powf(2.4) + 0.05);
        assert_eq!(shade_need(), 1.0);
        for i in 5..=100 {
            let v = i as f32 / 100.0;
            assert!(on(v) > 0.3 || white(v) > 4.5, "{v}: {} at {}", on(v), white(v));
            assert!(on(v) < 0.01 || white(v) < 5.6, "{v}: {} at {}", on(v), white(v));
        }
    }

    /// p627: as asked: the light is brightest in the middle of its length, as Apple's: all of it as far as a pill's top is flat, four fifths
    /// as soon as it bends (long before the round end), and never brighter again further round; the same on a big tile's corner.
    #[test]
    fn the_light_peaks_in_the_middle_of_the_line() {
        for (px1, (sx, sy)) in [(1.0f32, (SMOOTHING, 0.0)), (2.0, (SMOOTHING, 0.0)), (2.0, (SMOOTHING, SMOOTHING))] {
            let rad = 39.0 * px1;
            let reach = |s: f32| (1.0 + s) * rad;
            let (n, mid, o, px) = dark_sides(|| {
                bevel_of(rad, (reach(sx), reach(sy)), (sx, sy), 8.5 * px1, px1, 0.0, -1.0, false, 0.0, 0.0)
            });
            // (all the light across the line, in the column `t` corner radii from the end, softened over three columns as a screen's
            // pixels share it)
            let at = |t: f32| -> f32 {
                let x = o + (t * rad) as usize;
                let most = |x: usize| {
                    let c: Vec<u32> = (o..mid).map(|y| px[y * n + x] & 0xFF).collect();
                    c.windows(3).map(|w| w.iter().sum::<u32>()).max().unwrap()
                };
                (most(x - 1) + most(x) + most(x + 1)) as f32
            };
            let flat = at(1.6);
            assert!((at(1.55) / flat - 1.0).abs() < 0.03, "{px1}: {}", at(1.55) / flat);
            for t in [1.0, 1.1, 1.2] {
                assert!((0.72..0.93).contains(&(at(t) / flat)), "{px1} {sy} at {t}: {}", at(t) / flat);
            }
            assert!(at(0.6) < at(1.0) && at(0.4) < at(0.6), "{px1}");
        }
        // (it is one rule for every shape: a circle has it only in a short piece at its top)
        let circle = |deg: f32| {
            let c = deg.to_radians().cos();
            rim_lit(c) * rim_flat(c, 39.0 * (1.0 - c))
        };
        for (deg, apple) in [(0.0, 1.0), (2.0, 0.97), (3.0, 0.92), (4.0, 0.86), (6.0, 0.82), (10.0, 0.80), (16.0, 0.70)]
        {
            assert!((circle(deg) - apple).abs() < 0.08, "{deg}: {}", circle(deg));
        }
    }

    /// p625: the light under the pointer is only added to the glass, never painted over it, so the glass keeps its colour; it fades evenly
    /// from its middle to nothing, with no edge anywhere.
    #[test]
    fn the_light_under_the_pointer_keeps_the_colour_of_the_glass() {
        let px = shine_pixels();
        assert!(px.iter().all(|p| p >> 24 == 0), "nothing is painted");
        let row: Vec<u32> =
            px[SHINE * (SHINE / 2) + SHINE / 2..SHINE * (SHINE / 2 + 1)].iter().map(|p| p & 0xFF).collect();
        assert!(row[0] > 250 && row[SHINE / 2 - 1] == 0, "{row:?}");
        assert!(row.windows(2).all(|w| w[0] >= w[1] && w[0] - w[1] < 14), "{row:?}");
        // on violet glass: what is added is the same for every colour, so violet stays violet (painted white: it went grey)
        let glass = [140.0f32, 50.0, 200.0];
        let lit = glass.map(|c| c + 0.14 * 255.0);
        let painted = glass.map(|c| c + 0.14 * (255.0 - c));
        let rich = |c: [f32; 3]| c[2] - c[1];
        assert!((rich(lit) - rich(glass)).abs() < 0.01 && rich(painted) < rich(glass) - 20.0);
    }

    /// p627: the rims take the colour of the glass as Apple's do: what its light and its dark lines are on glass of these colours (measured:
    /// the glass, the line).
    #[test]
    fn the_rims_take_the_colour_of_the_glass_as_apples_do() {
        let on = |glass: [f32; 3], lit: u32, dark: u32| -> [f32; 3] {
            let g = glass.map(|v| v / 255.0);
            // (one pixel of it, at its strongest, as it is drawn: 0.85 strong)
            let p = colour_rim(&[(dark << 24) | (lit * 0x01_01_01)], rim_colours([g; 3], false))[0];
            [2u32, 1, 0].map(|n| {
                let c = ((p >> (8 * n)) & 0xFF) as f32 * 0.85;
                glass[2 - n as usize] * (1.0 - (p >> 24) as f32 / 255.0 * 0.85) + c
            })
        };
        let line = (RIM_SHADE * 255.0).round() as u32;
        // the dark one (p634: what is right beside the button, and the line there): as deep, and of the same colour
        for (glass, apple) in [
            ([74.0, 64.0, 60.0], [22.0, 18.0, 16.0]),
            ([107.0, 98.0, 94.0], [39.0, 33.0, 30.0]),
            ([147.0, 136.0, 131.0], [62.0, 52.0, 48.0]),
            ([154.0, 148.0, 151.0], [75.0, 69.0, 72.0]),
            ([222.0, 213.0, 204.0], [104.0, 94.0, 84.0]),
            ([222.0, 217.0, 215.0], [119.0, 113.0, 111.0]),
        ] {
            let ours = on(glass, 0, line);
            assert!(ours.iter().zip(apple).all(|(a, b)| (a - b).abs() < 18.0), "{glass:?}: {ours:?}, not {apple:?}");
        }
        // the light: over blue 15 % less red than green, over brown and grey all but white
        let more = |glass: [f32; 3]| {
            let o = on(glass, 100, 0);
            [0, 1, 2].map(|n| o[n] - glass[n])
        };
        let blue = more([45.0, 111.0, 168.0]);
        assert!((0.80..0.90).contains(&(blue[0] / blue[1])) && blue[2] >= blue[1], "{blue:?}");
        for glass in [[151.0, 130.0, 118.0], [128.0; 3], [20.0; 3]] {
            let m = more(glass);
            assert!(m.iter().all(|v| (v - 85.0).abs() < 5.0), "{glass:?}: {m:?}");
        }
        // (not known: as it is; and a pixel with nothing in it stays empty)
        assert_eq!(colour_rim(&[0x55_00_00_00, 0x40_40_40, 0], 0), [0x55_00_00_00, 0x40_40_40, 0]);
        assert_eq!(colour_rim(&[0], rim_colours([[0.1, 0.4, 0.9]; 3], true)), [0]);
    }

    /// p627: a pill eases into its round ends from its long sides, as Apple's; the outline that is drawn and the one the glass and the rims
    /// are worked out from are the same, and it never lies outside the plain pill.
    #[test]
    fn a_pill_eases_into_its_ends_as_apples_does() {
        let (hx, hy) = (87.0f32, 39.0f32);
        let (p, n) = smooth_corner_shape(hy, hy, SMOOTHING);
        let half = corner_half(hy, PILL_SMOOTHING, (1.0 + PILL_SMOOTHING) * hy);
        assert_eq!((long_smoothing(SMOOTHING, 0.0), long_smoothing(SMOOTHING, 1.0)), (PILL_SMOOTHING, SMOOTHING));
        for i in 0..=40 {
            let t = i as f32 / 40.0;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let at = |k: fn(&(f32, f32)) -> f32| half.iter().zip(w).map(|(q, w)| k(q) * w).sum::<f32>();
            let (x, y) = (at(|q| q.0), at(|q| q.1));
            for (a, b, wide) in [(hx, hy, true), (hy, hx, false)] {
                let (px, py) = if wide { (hx - x, hy - y) } else { (hy - y, hx - x) };
                let (d, nx, ny, _) = smooth_rr_dist(px, -py, a, b, p, n);
                assert!(d.abs() < 0.16, "{i}: {d}");
                assert!((nx * nx + ny * ny - 1.0).abs() < 1e-3 && nx >= 0.0 && ny <= 0.0, "{i}: {nx} {ny}");
                // (Apple's: 0.1 to 0.7 of a point inside the plain one where the light goes round)
                let plain = same_rr_dist(px, -py, a, b, p, n).0;
                assert!((-0.75..0.05).contains(&plain), "{i}: {plain}");
            }
        }
        // a circle and a big tile are as they were
        assert_eq!(smooth_rr_dist(30.0, 25.0, 39.0, 39.0, p, n), same_rr_dist(30.0, 25.0, 39.0, 39.0, p, n));
        let (p, n) = smooth_corner_shape(39.0, 87.0, SMOOTHING);
        assert_eq!(smooth_rr_dist(80.0, 60.0, 120.0, 87.0, p, n), same_rr_dist(80.0, 60.0, 120.0, 87.0, p, n));
        // and nothing of its rim lies outside it
        for (sx, sy) in [(PILL_SMOOTHING, 0.0), (0.0, PILL_SMOOTHING)] {
            let reach = |s: f32| (1.0 + s) * 39.0;
            let (n, mid, o, px) =
                dark_sides(|| bevel_of(39.0, (reach(sx), reach(sy)), (sx, sy), 8.5, 1.0, 0.0, -1.0, false, 0.0, 0.0));
            let (p, k) = smooth_corner_shape(39.0, 39.0, SMOOTHING);
            let (hx, hy) = if sx > 0.0 { (87.0, 39.0) } else { (39.0, 87.0) };
            for y in 0..mid {
                for x in 0..mid {
                    let at = |v: usize, h: f32| v as f32 + 0.5 - o as f32 - h;
                    let d = smooth_rr_dist(at(x, hx).min(0.0), at(y, hy).min(0.0), hx, hy, p, k).0;
                    // (p634: no light; the dark line is there, and no wider than it should be)
                    let there = px[y * n + x];
                    assert!(
                        (d < 0.85 || there & 0xFF_FF_FF == 0) && (d < 1.85 || there == 0),
                        "{sx} at {x}, {y}: {d} outside"
                    );
                }
            }
        }
    }

    /// p625: as asked: no rim ever spills over its edge: nothing of it lies outside the glass, on any corner, in any look (but the soft
    /// half of a pixel the edge itself runs through). p634: that is the light; the dark line lies outside, as Apple's, and is half a point.
    #[test]
    fn no_rim_spills_over_the_edge() {
        for (pale, deep) in [(false, false), (true, false), (false, true)] {
            for (rad, px1) in [(12.0f32, 1.0f32), (24.0, 1.0), (40.0, 1.25), (52.0, 1.5), (40.0, 2.0)] {
                PALE_RIMS.with(|c| c.set(pale));
                DEEP_RIMS.with(|c| c.set(deep));
                let (n, mid, o, px) =
                    dark_sides(|| bevel_pixels(rad, rad, 0.0, 8.0 * px1, px1, 0.0, -1.0, false, 0.0, 0.0));
                PALE_RIMS.with(|c| c.set(false));
                DEEP_RIMS.with(|c| c.set(false));
                for y in 0..mid {
                    for x in 0..mid {
                        let (dx, dy) = (rad + o as f32 - x as f32 - 0.5, rad + o as f32 - y as f32 - 0.5);
                        let out = if dx > 0.0 && dy > 0.0 { dx.hypot(dy) } else { dx.max(dy) } - rad;
                        let there = px[y * n + x];
                        let dark = if pale || deep { 0.0 } else { (RIM_OUT * px1).max(1.0) };
                        assert!(
                            (out < 0.75 || there & 0xFF_FF_FF == 0) && (out < 0.75 + dark || there == 0),
                            "{rad} x{px1} {pale} {deep}: at {x}, {y}, {out} outside"
                        );
                    }
                }
            }
        }
    }

    /// p625: over something very dark there is some light at every degree round, so glass over a black window has an end everywhere; never
    /// much of it down the sides, and no dark line.
    #[test]
    fn over_black_the_rim_has_no_gap() {
        DEEP_RIMS.with(|c| c.set(true));
        let all =
            [(40.0f32, 1.0f32), (24.0, 1.0), (52.0, 1.5), (40.0, 2.0)].map(|(rad, px1)| round_the_rim(rad, px1, false));
        DEEP_RIMS.with(|c| c.set(false));
        for v in all {
            // (a line across the pixels' corners shares its light between two of them)
            let light = |d: usize| v[d.saturating_sub(2)..=(d + 2).min(90)].iter().map(|p| p.0).fold(0.0, f32::max);
            assert!((0..=90).all(|d| light(d) > 13.0) && v.iter().all(|p| p.1 < 2.0), "{v:?}");
            assert!((36.0..=56.0).contains(&v[90].0) && v[90].0 < v[0].0 * 0.75, "{v:?}");
        }
    }

    /// p623: on light glass the line goes all the way round, thin and grey, darker at the sides than along the top (it had gaps).
    #[test]
    fn the_rim_on_light_glass_goes_all_the_way_round() {
        let v = round_the_rim(40.0, 1.0, true);
        // (a line across the pixels' corners shares its grey between two of them)
        assert!(v.iter().all(|(_, d)| *d > 5.0), "{v:?}");
        let (top, side) = (v[2].1, v[88].1);
        assert!(side > top * 2.0 && side < 62.0, "{top} {side}");
    }

    /// p623: the light is one bright line with a glow that fades into the glass; the dark line is a line and nothing more: no glow beside it.
    /// p627: and Apple's last bit of light goes on inside the dark line.
    #[test]
    fn the_light_has_a_glow_and_the_dark_has_none() {
        let run = |side: bool| -> Vec<(f32, f32)> {
            let (n, mid, o, px) = dark_sides(|| bevel_pixels(36.0, 36.0, 0.0, 8.5, 1.0, 0.0, -1.0, false, 0.0, 0.0));
            (0..12)
                .map(|i| {
                    // (p634: the dark line is the first pixel outside the edge)
                    let p = if side { px[mid * n + o + i - 1] } else { px[(o + i) * n + mid] };
                    let l = (p & 0xFF) as f32;
                    (l, (p >> 24) as f32 - l * PAINTED)
                })
                .collect()
        };
        let (top, side) = (run(false), run(true));
        assert!(top[1].0 < top[0].0 * 0.55 && top[1].0 > top[0].0 * 0.30, "{top:?}");
        // (the glow can be seen for five points and is gone, not cut off, where the picture ends)
        assert!(top.windows(2).all(|w| w[1].0 <= w[0].0) && top[4].0 > 2.5 && top[11].0 < 2.0, "{top:?}");
        assert!(side[0].1 > 84.0 && side[1..].iter().all(|s| s.1 < 2.0), "{side:?}");
        assert!(side[0].0 < 1.0 && side[1..].iter().all(|s| s.0 < top[0].0 * 0.09), "{side:?}");
    }

    /// p630: the glow inside the edge is as strong as Apple's at every depth (of 255, in points from the edge; a button's top and foot, the mean
    /// of twenty places), and next to nothing of it goes round a corner.
    #[test]
    fn the_glow_in_the_edge_is_as_strong_as_apples() {
        for (depth, apple) in [(1.97, 19.0), (2.5, 14.5), (3.1, 11.5), (3.9, 8.0), (5.1, 5.0), (6.2, 3.0), (7.3, 1.5)] {
            // (the light starts at the edge and its line is 1.5 wide; as strong as it is drawn along a button's top)
            let ours = rim_halo(depth - 1.5, 1.0) * rim_lit(1.0) * 0.85 * 255.0;
            assert!((ours - apple).abs() < 2.5, "{ours} at {depth}, Apple's {apple}");
        }
        let round = |deg: f32| {
            let u = deg.to_radians().cos();
            rim_halo(1.0, u) * rim_lit(u) / (rim_halo(1.0, 1.0) * rim_lit(1.0))
        };
        assert!((0.4..=0.7).contains(&round(25.0)), "{}", round(25.0));
        assert!((0.05..0.15).contains(&round(45.0)) && round(60.0) < 0.001, "{} {}", round(45.0), round(60.0));
        assert!((0..90).all(|d| round(d as f32 + 1.0) <= round(d as f32)));
    }

    /// p627: how much light and how much dark there is in the whole width of the rim, in points of plain white and plain black: Apple's, on
    /// every screen (100 to 200 %), the foot as the top; and no light at all past the edge.
    #[test]
    fn the_rim_is_as_strong_as_apples() {
        for px1 in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let rad = (36.0 * px1).round();
            let (n, mid, o, px) =
                dark_sides(|| bevel_pixels(rad, rad, 0.0, 8.5 * px1, px1, 0.0, -1.0, false, 0.0, 0.0));
            // (as it is drawn: `menubar::cc_rim` has it 0.85 strong)
            let sum = |of: &dyn Fn(usize) -> u32, dark: bool| -> f32 {
                (0..mid)
                    .map(|i| {
                        let p = of(i);
                        if dark {
                            (p >> 24) as f32
                        } else {
                            (p & 0xFF) as f32
                        }
                    })
                    .sum::<f32>()
                    / 255.0
                    * 0.85
                    / px1
            };
            let (top, foot) = (sum(&|i| px[i * n + mid], false), sum(&|i| px[(n - 1 - i) * n + mid], false));
            let side = sum(&|i| px[mid * n + i], true);
            // (p630: 0.65 before, with the glow too weak)
            // (p633: and 0.63 now, as measured pixel by pixel)
            assert!((0.60..=0.70).contains(&top) && (top - foot).abs() < 0.005, "{px1}: {top} {foot}");
            assert!((0.34..=0.41).contains(&side), "{px1}: {side}");
            // (nothing outside, and the line is where it is brightest)
            // (p634: no light, that is: the dark line is there)
            assert!((0..o).all(|i| px[i * n + mid] == 0 && px[mid * n + i] & 0xFF_FF_FF == 0), "{px1}");
            // (p633: right at the edge, and less and less from there)
            let line = |i: usize| px[(o + i) * n + mid] & 0xFF;
            assert!((0..mid - o - 1).all(|i| line(i) >= line(i + 1)) && line(0) > line(2), "{px1}");
            // (never a white hairline: Apple's brightest is under half white)
            assert!((0..mid).all(|i| (px[i * n + mid] & 0xFF) as f32 * 0.85 < 0.50 * 255.0), "{px1}");
        }
        // p633: pixel by pixel against its pictures, which have 1.61 pixels to one of our points: 37 tops and feet, each line against the
        // glass seven pixels in
        let (n, mid, o, px) = dark_sides(|| bevel_pixels(60.0, 60.0, 0.0, 13.7, 1.611, 0.0, -1.0, false, 0.0, 0.0));
        let line = |i: usize| (px[(o + i) * n + mid] & 0xFF) as f32 * 0.85;
        for (i, there) in [112.0f32, 64.0, 20.0, 12.0, 5.0, 2.0].into_iter().enumerate() {
            let is = line(i) - line(6);
            assert!((is - there).abs() < 7.0, "{i}: {is} for {there}");
        }
    }
}
