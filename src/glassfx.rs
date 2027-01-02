//! The live glass in one pass on the graphics card: a small shader (a Direct2D custom effect) that bends the blurred picture at
//! the rim (three bends a little apart for the rainbow, or one), lays the frost over it and cuts it to the glass's shape. It does
//! what nine of Direct2D's own effects did one after another (three displacement maps, three colour picks, their sum, the frost
//! laid over and the shape's mask), each of which read and wrote a whole picture: the same look for much less work.
//!
//! The shader is compiled once, when the glass starts, by Windows' own shader compiler (d3dcompiler_47.dll, part of Windows 10
//! and 11). If anything here fails, the glass keeps using Direct2D's own effects, as before.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use windows::core::{implement, w, ComObjectInterface, IUnknown, Interface, Ref, Result, GUID, HRESULT, PCSTR};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, RECT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;

/// The effect's class, and its shader's.
const CLSID_GLASSFX: GUID = GUID::from_u128(0x6b1f0c52_4a7e_4f0e_9d2b_7c1e5a3d9f41);
const SHADER_ID: GUID = GUID::from_u128(0x2e9d7a10_83c4_4b6f_a51e_0f4c6b2d8e73);
/// p627: and the lens glass' (see `HLSL_LENS`).
const CLSID_LENSFX: GUID = GUID::from_u128(0x51c7e3a4_9b02_4d1c_8f36_d20a7b94c6e5);
const LENS_SHADER_ID: GUID = GUID::from_u128(0xa84f1d67_35be_47c9_b0d2_6e13f85a7c29);

/// The shader: input 0 the blurred picture (sampled where the bend says), 1 the map (how far each pixel looks: red across, green
/// down, the middle = not at all; blue: how much of the glass shows, its shape), 2 the frost. `scales`: how far the red, green
/// and blue bends reach (pixels at full strength), and 1 in the last place for the rainbow (else all three colours together).
/// `to_r`, `to_g`, `to_b`: what each colour is made of (`to_r`'s last place: 1 = there is frost).
///
/// p613: the same picture with much less work:
/// - The map is read first: where no glass shows (the room round it, its corners' outsides) nothing else is read at all.
/// - Where the glass does not bend, the three colours look at the same spot: one look instead of three.
/// - Each look works out only the colour it is for (one sum, not a whole colour matrix), and the colours are kept multiplied by
///   their transparency (no division): M(c / a) held between 0 and 1, times a, is M(c) held between 0 and a.
/// - The bend and the shape share one map of 8 bytes a pixel (it was 16 and 4), and no frost means no look at it.
///
/// p620: the range of the glass moves for the words on it, only where they could not be read (`to_g`'s and `to_b`'s last places:
/// how much of it, for white words and for dark ones; see `shifted`).
/// p629: Apple's grey glass (`veil`'s third place) never does that: see `GREY`.
/// p628: and its colours are held in range after the grey is over them, not before: over yellow, no blue at all, richer yellow is less than
/// none, and cut off at none first the grey put a flat 34 back in, so it came out olive. Apple's over yellow is a golden brown.
const HLSL: &str = r#"
Texture2D InputTexture0 : register(t0);
SamplerState InputSampler0 : register(s0);
Texture2D InputTexture1 : register(t1);
SamplerState InputSampler1 : register(s1);
Texture2D InputTexture2 : register(t2);
SamplerState InputSampler2 : register(s2);
cbuffer constants : register(b0) { float4 scales; float4 to_r; float4 to_g; float4 to_b; float4 veil; };

float4 main(float4 pos : SV_POSITION, float4 scene : SCENE_POSITION, float4 uv0 : TEXCOORD0, float4 uv1 : TEXCOORD1,
            float4 uv2 : TEXCOORD2) : SV_Target
{
    float3 map = InputTexture1.SampleLevel(InputSampler1, uv1.xy, 0).rgb;
    [branch] if (map.b <= 0.0) { return float4(0.0, 0.0, 0.0, 0.0); }
    float2 off = map.rg - 32768.0 / 65535.0;
    float4 p = InputTexture0.SampleLevel(InputSampler0, uv0.xy + off * scales.x * uv0.zw, 0);
    float3 c = float3(dot(p.rgb, to_r.rgb), dot(p.rgb, to_g.rgb), dot(p.rgb, to_b.rgb));
    float4 lim = p.aaaa;
    [branch] if (scales.w * dot(off, off) > 0.0)
    {
        float4 g = InputTexture0.SampleLevel(InputSampler0, uv0.xy + off * scales.y * uv0.zw, 0);
        float4 b = InputTexture0.SampleLevel(InputSampler0, uv0.xy + off * scales.z * uv0.zw, 0);
        c.g = dot(g.rgb, to_g.rgb);
        c.b = dot(b.rgb, to_b.rgb);
        lim = float4(p.a, g.a, b.a, (p.a + g.a + b.a) / 3.0);
    }
    float4 o = float4(clamp(c, -veil.z * lim.rgb, (1.0 + veil.z) * lim.rgb), lim.a);
    [branch] if (to_r.w > 0.0)
    {
        float4 f = InputTexture2.SampleLevel(InputSampler2, uv2.xy, 0);
        o = f + o * (1.0 - f.a);
    }
    [branch] if (veil.w > 0.0) { o.rgb *= map.g; }
    [branch] if (veil.x > 0.0) { o.rgb = clamp(lerp(o.rgb, o.aaa * veil.y, veil.x), 0.0, o.a); }
    [branch] if (to_g.w > 1.5)
    {
        float y = dot(o.rgb, float3(0.2126, 0.7152, 0.0722));
        o.rgb = clamp(o.rgb + (0.251 + 0.247 / (1.0 + exp((0.3425 - y) * 44.4)) - y) * o.a, 0.0, o.a);
    }
    else if (to_g.w + to_b.w > 0.0)
    {
        float y = dot(o.rgb, float3(0.2126, 0.7152, 0.0722)) / max(o.a, 0.0001);
        float over = max(y - 0.40, 0.0);
        float low = y - to_g.w * (over - 0.14 * (1.0 - exp(-over / 0.14)));
        float under = max(0.64 - low, 0.0);
        float lift = to_b.w * (under - 0.14 * (1.0 - exp(-under / 0.14)));
        o.rgb = lerp(o.rgb * (low / max(y, 0.0001)), o.aaa, lift / max(1.0 - low, 0.0001));
    }
    return o * map.b;
}
"#;

/// p627: the same glass with its lens worked out here, from the piece's shape as it is in this very picture, instead of read from a map made
/// for one size: the bent edge goes along with a piece that grows. Input 0 its heavy blur, 1 its light one, 2 a ruler (each pixel's own
/// place). What `area`, `edge`, `soft` and `pill` are: see `Lens::numbers`. As lean as it goes: the flat middle of a piece, most of it,
/// takes one look and none of the lens' sums; a round corner takes no powers; and at the edge only the light blur is split into its
/// colours (in the heavy one it could not be seen).
///
/// Apple's launcher, measured: right at its edge it hardly blurs, so what the edge bends can be seen, and that is what makes it look like a
/// thick piece of glass; the heavy blur its words lie on is only in the middle.
/// (Its colour is the other shader's own last lines: see `lens_code`.)
const HLSL_LENS: &str = r#"
Texture2D InputTexture0 : register(t0);
SamplerState InputSampler0 : register(s0);
Texture2D InputTexture1 : register(t1);
SamplerState InputSampler1 : register(s1);
Texture2D InputTexture2 : register(t2);
SamplerState InputSampler2 : register(s2);
Texture2D InputTexture3 : register(t3);
SamplerState InputSampler3 : register(s3);
cbuffer constants : register(b0)
{
    float4 scales; float4 to_r; float4 to_g; float4 to_b; float4 veil; float4 area; float4 edge; float4 soft; float4 pill;
};

float4 main(float4 pos : SV_POSITION, float4 scene : SCENE_POSITION, float4 uv0 : TEXCOORD0, float4 uv1 : TEXCOORD1,
            float4 uv2 : TEXCOORD2, float4 uv3 : TEXCOORD3) : SV_Target
{
    float2 q = InputTexture2.SampleLevel(InputSampler2, uv2.xy, 0).rg * 2048.0 - area.xy;
    float2 a = abs(q) - area.zw;
    float m = max(a.x, a.y);
    float3 map = float3(0.0, 0.0, 1.0);
    float2 off = float2(0.0, 0.0);
    float heavy = 1.0;
    float raw = 0.0;
    [branch] if (m > pill.z || min(a.x, a.y) > 0.0)
    {
        float deep = edge.x - m;
        float2 v = a.x > a.y ? float2(1.0, 0.0) : float2(0.0, 1.0);
        [branch] if (min(a.x, a.y) > 0.0)
        {
            float far = length(a);
            v = a;
            deep = edge.x - far;
            [branch] if (edge.y > 2.001)
            {
                float2 u = max(a / edge.x, 0.0001);
                v = pow(u, edge.y - 1.0);
                deep = far * (pow(dot(v, u), -1.0 / edge.y) - 1.0);
            }
        }
        [branch] if (pill.x != 0.0)
        {
            float2 w = pill.x > 0.0 ? float2(a.x, v.y) : float2(a.y, v.x);
            float g = exp2(min((edge.x - w.x) * pill.y - 11.96136, 30.0));
            deep -= abs(pill.x) * g / ((g + 1.0) * (g + 1.0)) * w.y / length(v);
        }
        map.b = saturate(1.5 + deep);
        [branch] if (map.b <= 0.0) { return float4(0.0, 0.0, 0.0, 0.0); }
        deep = max(deep, 0.0);
        heavy = saturate((deep - soft.x) * soft.y);
        heavy *= heavy * (3.0 - 2.0 * heavy);
        [branch] if (pill.w < 0.0)
        {
            raw = saturate(1.0 + deep * pill.w);
            raw *= raw * (3.0 - 2.0 * raw);
        }
        [branch] if (soft.w + pill.w > 0.0)
        {
            float low = saturate(0.5 + 0.5 * q.y / (area.w + edge.x));
            heavy *= 1.0 - low * (soft.w + pill.w * low);
        }
        float pull = 1.0 - deep * edge.w;
        [branch] if (pull > 0.0)
        {
            float2 r = max(a + edge.z, 0.0);
            off = (q < 0.0 ? r : -r) * rsqrt(max(dot(r, r), 0.00000001));
            pull *= pull;
            off *= pull * pull * (1.0 + 1.4 * abs(off.x * off.y)) * (1.0 - soft.z * max(-off.y, 0.0));
        }
    }
    float bent = dot(off, off);
    float4 p = float4(0.0, 0.0, 0.0, 0.0);
    [branch] if (heavy > 0.0) { p = InputTexture0.SampleLevel(InputSampler0, uv0.xy + off * scales.y * uv0.zw, 0) * heavy; }
    float4 g = p;
    float4 b = p;
    [branch] if (heavy < 1.0)
    {
        float light = 1.0 - heavy;
        float4 mid = InputTexture1.SampleLevel(InputSampler1, uv1.xy + off * scales.y * uv1.zw, 0) * light;
        [branch] if (raw > 0.0) { mid += (InputTexture3.SampleLevel(InputSampler3, uv3.xy, 0) * light - mid) * raw; }
        g += mid;
        [branch] if (scales.w * bent > 0.0)
        {
            p += InputTexture1.SampleLevel(InputSampler1, uv1.xy + off * scales.x * uv1.zw, 0) * light;
            b += InputTexture1.SampleLevel(InputSampler1, uv1.xy + off * scales.z * uv1.zw, 0) * light;
        }
        else { p = g; b = g; }
    }
    float3 c = float3(dot(p.rgb, to_r.rgb), dot(g.rgb, to_g.rgb), dot(b.rgb, to_b.rgb));
    float4 o = float4(clamp(c, 0.0, float3(p.a, g.a, b.a)), g.a);
"#;

/// p627: the lens' whole program: its own part, then the tint and the range as the other shader has them, word for word.
fn lens_code() -> String {
    let from = HLSL.find("    [branch] if (veil.x > 0.0)").unwrap_or(HLSL.len());
    format!("{HLSL_LENS}{}", &HLSL[from..])
}

/// p627: a piece of lens glass, all in the pixels of its picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    /// where its middle is, half its size, and its corner's radius
    pub mid: (f32, f32),
    pub half: (f32, f32),
    pub rad: f32,
    /// how far from a corner its bend begins to turn round it, and how wide the bent edge is
    pub turn: f32,
    pub band: f32,
    /// how deep in the heavy blur begins and is all there is, how much of the bend the foot has, and how much lighter its blur is there
    pub blur: (f32, f32),
    pub foot: f32,
    pub thin: f32,
    /// p633: how much of the nearly sharp picture shows at the foot, less and less of it going up (the search bar)
    pub clear: f32,
    /// p635: how deep in the picture as it is has gone over into the lighter of the two blurs (0: it shows nowhere; Siri's panel, whose blur
    /// grows from its edge inwards, and which bends nothing)
    pub near: f32,
}

impl Lens {
    /// What the shader is told of it (`area`, `edge`, `soft`, `pill`).
    pub fn numbers(&self) -> [f32; 16] {
        let (hx, hy) = (self.half.0.max(0.5), self.half.1.max(0.5));
        let (short, long) = (hx.min(hy), hx.max(hy));
        let (p, n) = crate::gfx::smooth_corner_shape(self.rad, short, crate::gfx::SMOOTHING);
        let (k, rad) = crate::gfx::pill_part(short, long, p, n);
        // (everything that is the same for every pixel is worked out here, once)
        // (p632: a piece thinner than two of these pixels, on its way out, stopped the app here: the least was more than the most)
        let (band, turn, thin) =
            (self.band.max(0.5), self.turn.max(1.0).min(short.max(1.0)), self.thin.clamp(0.0, 1.0));
        let clear = self.clear.clamp(0.0, 1.0);
        let (from, full) = (self.blur.0, self.blur.1.max(self.blur.0 + 0.5));
        [
            self.mid.0,
            self.mid.1,
            hx - p,
            hy - p,
            p,
            n,
            turn - p,
            1.0 / band,
            from,
            1.0 / (full - from),
            1.0 - self.foot.clamp(0.0, 1.0),
            thin,
            // (the bump of `gfx::pill_edge`; its sign says which way the shape is long)
            4.0 * 0.0173 * k * rad * if hx > hy { 1.0 } else { -1.0 },
            2.0 * std::f32::consts::LOG2_E / (0.213 * rad),
            // (from here in nothing bends and the heavy blur is all there is: one look and done. With a clear foot: nowhere)
            if thin + clear > 0.0 { -1.0e6 } else { p - band.max(full) },
            if self.near > 0.0 { -1.0 / self.near.max(0.5) } else { clear },
        ]
    }
}

/// What the shader is given: how far the colours reach (and whether they part at all), then what each colour is made of, from the
/// colour matrix as Direct2D has it (a row for each colour that comes in). `scales`' last place: 1 a single bend, + 2 frost, + 4 (p633)
/// the map's green says how much of the picture's light is left at each place (the soft shade behind a whole panel; it never bends).
/// p622: and, last, the tint of the Liquid Glass slider: how much, how light (see `veil_look`).
fn constants(scales: [f32; 4], m: &[f32; 20]) -> [f32; 20] {
    let single = scales[3] as i32 & 1 == 1;
    let frost = scales[3] as i32 & 2 == 2;
    let apart = !single && (scales[0] != scales[1] || scales[0] != scales[2]);
    let mut c = [0f32; 20];
    c[..3].copy_from_slice(&scales[..3]);
    c[3] = f32::from(u8::from(apart));
    for out in 0..3 {
        for of in 0..3 {
            c[4 + out * 4 + of] = m[of * 4 + out];
        }
    }
    c[7] = f32::from(u8::from(frost));
    c[19] = f32::from(u8::from(scales[3] as i32 & 4 == 4));
    // (the matrix's last row adds nothing to the glass's colour: it carries the range, see `shift_look`)
    (c[11], c[15]) = (m[16], m[17]);
    // (p627: a tone past 1 says that the glass is Apple's grey one, see `grey_look`)
    let grey = m[19] >= GREY_MARK;
    (c[16], c[17], c[18]) = (m[18], if grey { m[19] - GREY_MARK } else { m[19] }, f32::from(u8::from(grey)));
    c
}

/// p627: what `grey_look` adds to the tint's tone to say so.
const GREY_MARK: f32 = 2.0;

/// p627: Apple's grey tint, always there, whatever is behind: how much of the glass it covers and how light it is.
/// p629: measured again in 7,500 places of a screenshot of macOS 27's Control Center against one of the bare desktop behind it, pixel for
/// pixel: 61 % of what is behind, its colours 1.8 times as rich, and 39 % of this one grey, within 1.3 of 255 on average, from nearly black
/// to nearly white. One straight line: light glass over something light. (Until 628 ours stopped at a middling tone there, for its white
/// words, and everything light came out as the same mud: mustard over yellow, a flat grey over white.)
pub const GREY: (f32, f32) = (0.39, 81.0 / 255.0);

/// p629: how much of it lists of small words have (a menu, a control's page): light glass is for a button with a word or two on it, but a whole
/// list in white could hardly be read there. Over white as dark as before; every colour still comes through.
pub const GREY_LIST: f32 = 0.60;

/// p628: the dock's grey: how much of its glass it covers and how light it is.
/// p633: Apple's: a light one, not a breath of the Control Center's dark one. Measured in nine frames of a film where two sharp lines of the
/// wallpaper run behind the dock, against the same screen without a dock, and along the dock's edges in five stills: three quarters of what is
/// behind, its colours 1.77 times as rich, and 33 to 42 of 255 more light.
/// p634: a breath more, and lighter: films show greys some nine steps darker than they are. On the sharp pictures it is .74 of what is behind and
/// 40 more.
pub const GREY_DOCK: (f32, f32) = (0.26, 0.60);
/// p635: and in dark mode, where Apple's dock has another one: 0.936 of what the light one shows there, less 17 of 255, to within half a step in
/// 2,500 places of eleven sharp pictures against two of the light one over the very same desktop. (Ours stayed light in dark mode.)
pub const GREY_DOCK_DARK: (f32, f32) = (0.307, 0.26);

/// p634: Apple's menus are one sheet each: a milky one with dark words where the system is light, a dark one with white words where it is dark
/// (how much of what is behind it covers, and how light it is). The light one was measured in 460,000 places of three pictures of macOS 27
/// against the very desktop behind each, to 4 of 255, and looked at in a fourth; the dark one in 105,000 places of the one picture there is,
/// to 5. All the colours behind still come through, 1.8 times as rich.
///
/// p635: measured again with the wide veil (see `sheet_veil`) in it: the light one a little thinner. The dark one goes along a curve of its own
/// (see `dark_sheet`): ten pictures of the same dark menu over ten different colours.
pub const SHEET_LIGHT: (f32, f32) = (0.47, 1.118);
pub const SHEET_DARK: (f32, f32) = (0.59, 0.368);

/// p635: a menu's glass has two blurs, not one: a tight one, through which shapes still show, and under it a veil of everything round them.
/// Read off eighteen pictures of one screen that differ in a single row of colour behind the menu: how that row's edge fades is exactly the
/// blur. How much of the glass the veil is, how wide it blurs and how wide the tight one does, in points (the light sheet, the dark one). On
/// the three light menus over a wallpaper it brings 97 of 100 places within 10 of 255, one blur 90.
pub fn sheet_veil(grey: f32) -> Option<(f32, f32, f32)> {
    match grey {
        g if g == SHEET_LIGHT.0 => Some((0.42, 60.0, 9.5)),
        g if g == SHEET_DARK.0 => Some((0.43, 35.0, 5.5)),
        _ => None,
    }
}

/// p635: how light the dark sheet is where the plain sum of glass and tint gives `y` (0 - 1; the shader has the same line): dark things are
/// lifted off black, and from a middling grey on it hardly gets any lighter, so white words are read on it over anything.
pub fn dark_sheet(y: f32) -> f32 {
    0.251 + 0.247 / (1.0 + ((0.3425 - y) * 44.4).exp())
}

/// p633: how light the grey is, of which this much covers the glass (the dock's is lighter than everything else's).
pub fn grey_tone(amount: f32) -> f32 {
    [GREY_DOCK, GREY_DOCK_DARK, SHEET_LIGHT, SHEET_DARK].iter().find(|g| g.0 == amount).map_or(GREY.1, |g| g.1)
}

/// p627: the grey tint where the glass cannot be kept dark enough for its white words by itself (no one-pass shader, no live glass): more
/// of a darker grey. The same as Apple's over black, and never lighter than white words can be read on.
pub const GREY_SAFE: (f32, f32) = (0.55, 0.236);

/// p627: the colour of the clear glass over something of this colour (0 - 1), near enough for its rims (see `gfx::set_over`): as the shader
/// has it, for white words. (p628: `grey`: how much of the grey tint it has.)
pub fn seen(behind: [f32; 3], grey: f32) -> [f32; 3] {
    let luma = |c: [f32; 3]| c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
    let l = luma(behind);
    let c = behind.map(|v| ((l + (v - l) * 1.8) * (1.0 - grey) + grey * grey_tone(grey)).clamp(0.0, 1.0));
    if grey == SHEET_DARK.0 {
        let c = behind.map(|v| (l + (v - l) * 1.8) * (1.0 - grey) + grey * SHEET_DARK.1);
        let y = luma(c);
        return c.map(|v| (v + dark_sheet(y) - y).clamp(0.0, 1.0));
    }
    if grey >= GREY.0 || grey == GREY_DOCK.0 || grey == GREY_DOCK_DARK.0 {
        return c;
    }
    let y = luma(c);
    let over = (y - 0.40).max(0.0);
    let low = y - (over - 0.14 * (1.0 - (-over / 0.14).exp()));
    c.map(|v| v * low / y.max(0.0001))
}

/// p627: two tints over each other as one: first `a`, then `b` on top of it (each: how much, how light).
pub fn both_tints(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    let all = 1.0 - (1.0 - a.0) * (1.0 - b.0);
    if all <= 0.0 {
        return (0.0, 0.0);
    }
    (all, ((1.0 - b.0) * a.0 * a.1 + b.0 * b.1) / all)
}

/// p627: `veil_look` for Apple's grey glass (with whatever tint lies on it). p629: its range is never moved: it is as light as what is
/// behind it makes it, as Apple's (and the shader has less to do).
pub fn grey_look(look: &mut [u8], amount: f32, tone: f32) {
    veil_look(look, amount, tone);
    if let Some(b) = look.get_mut(64..72) {
        b.fill(0);
    }
    if let Some(b) = look.get_mut(76..80) {
        b.copy_from_slice(&(tone.clamp(0.0, 1.2) + GREY_MARK).to_le_bytes());
    }
}

/// p620: puts into the glass's colour (its bytes, see `set_look_on`) how far its range moves for the words on it: `ink` 0 for white
/// words, 1 for dark ones, between the two on the way from one to the other.
pub fn shift_look(look: &mut [u8], ink: f32) {
    let ink = ink.clamp(0.0, 1.0);
    for (at, v) in [(64, 1.0 - ink), (68, ink)] {
        if let Some(b) = look.get_mut(at..at + 4) {
            b.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// p635: the glass goes along the dark sheet's own curve (see `dark_sheet`).
pub fn dark_look(look: &mut [u8]) {
    shift_look(look, 0.0);
    if let Some(b) = look.get_mut(64..68) {
        b.copy_from_slice(&2.0f32.to_le_bytes());
    }
}

/// p622: puts into the glass's colour (its bytes, see `set_look_on`) how much of it a plain tint covers (0 - 1) and how light that tint
/// is (0 black - 1 white).
pub fn veil_look(look: &mut [u8], amount: f32, tone: f32) {
    for (at, v) in [(72, amount.clamp(0.0, 1.0)), (76, tone.clamp(0.0, 1.0))] {
        if let Some(b) = look.get_mut(at..at + 4) {
            b.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// p636: puts into the glass's colour that it is lighter than what is behind it, never more than white: a little of a tint (0.08) that is
/// lighter than white itself, so the shader has nothing new to do. `lift`: how light black becomes (0 - 0.15; the tint has to stay under
/// `GREY_MARK`, past which it is taken for the grey glass).
pub fn lift_look(look: &mut [u8], lift: f32) {
    const PART: f32 = 0.08;
    for (at, v) in [(72, PART), (76, lift.clamp(0.0, 0.15) / PART)] {
        if let Some(b) = look.get_mut(at..at + 4) {
            b.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// p622: the same tint worked into a colour matrix of Direct2D's own (for a PC without the one-pass shader).
pub fn veil_plain(look: &mut [u8], amount: f32, tone: f32) {
    let (k, add) = (1.0 - amount.clamp(0.0, 1.0), amount.clamp(0.0, 1.0) * tone.clamp(0.0, 1.2));
    if look.len() != 80 || amount <= 0.0 {
        return;
    }
    for (i, b) in look.chunks_exact_mut(4).enumerate() {
        let (row, col) = (i / 4, i % 4);
        let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let v = match (row, col) {
            (_, 3) => v,
            (4, _) => v * k + add,
            (0..=2, _) => v * k,
            _ => v,
        };
        b.copy_from_slice(&v.to_le_bytes());
    }
}

const XML: &str = "<?xml version='1.0'?>\
<Effect>\
<Property name='DisplayName' type='string' value='Notch glass'/>\
<Property name='Author' type='string' value='Dynamic Notch'/>\
<Property name='Category' type='string' value='Stylize'/>\
<Property name='Description' type='string' value='Liquid glass in one pass'/>\
<Inputs>\
<Input name='Source'/>\
<Input name='Bend'/>\
<Input name='Frost'/>\
</Inputs>\
<Property name='Scales' type='vector4'>\
<Property name='DisplayName' type='string' value='Scales'/>\
<Property name='Default' type='vector4' value='(0.0, 0.0, 0.0, 1.0)'/>\
</Property>\
<Property name='Look' type='matrix5x4'>\
<Property name='DisplayName' type='string' value='Look'/>\
<Property name='Default' type='matrix5x4' value='(1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0)'/>\
</Property>\
</Effect>";

/// The compiled shader (None when this PC cannot compile it).
fn bytecode() -> Option<&'static [u8]> {
    static CODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    CODE.get_or_init(|| compile(HLSL)).as_deref()
}

/// p627: the lens'.
fn lens_bytecode() -> Option<&'static [u8]> {
    static CODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    CODE.get_or_init(|| compile(&lens_code())).as_deref()
}

fn compile(program: &str) -> Option<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errs: Option<ID3DBlob> = None;
        let r = D3DCompile(
            program.as_ptr() as *const _,
            program.len(),
            PCSTR(c"glassfx".as_ptr() as *const u8),
            None,
            None,
            PCSTR(c"main".as_ptr() as *const u8),
            PCSTR(c"ps_4_0".as_ptr() as *const u8),
            // (D3DCOMPILE_OPTIMIZATION_LEVEL3)
            1 << 15,
            0,
            &mut code,
            Some(&mut errs),
        );
        if let Err(e) = r {
            let msg = errs
                .map(|b| {
                    let s = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                    String::from_utf8_lossy(s).into_owned()
                })
                .unwrap_or_default();
            crate::log!("glass shader: could not be compiled ({e}) {msg}");
            return None;
        }
        let b = code?;
        Some(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

#[implement(ID2D1EffectImpl, ID2D1DrawTransform)]
struct GlassFx {
    info: RefCell<Option<ID2D1DrawInfo>>,
    scales: Cell<[f32; 4]>,
    /// p560: the glass's colour (Direct2D's colour matrix: 5 rows of 4)
    look: Cell<[f32; 20]>,
    /// p627: the lens it works out itself (see `Lens::numbers`; none: it reads its bend from a map)
    lens: Cell<Option<[f32; 16]>>,
}

impl GlassFx {
    /// Its shader, and that one's program.
    fn shader(&self) -> (&'static GUID, Option<&'static [u8]>) {
        match self.lens.get() {
            Some(_) => (&LENS_SHADER_ID, lens_bytecode()),
            None => (&SHADER_ID, bytecode()),
        }
    }
    /// p635: the lens has the picture as it is as well (its last one).
    fn inputs(&self) -> u32 {
        if self.lens.get().is_some() {
            4
        } else {
            3
        }
    }
    /// How far the bends reach at most (pixels), with a little to spare: the blurred picture is asked for that much further
    /// round each side.
    fn reach(&self) -> i32 {
        let s = self.scales.get();
        let m = s[0].abs().max(s[1].abs()).max(s[2].abs());
        // (the map holds up to half of it each way; the lens all of it)
        let k = if self.lens.get().is_some() { 1.0 } else { 0.5 };
        (m * k).ceil() as i32 + 2
    }
}

impl ID2D1EffectImpl_Impl for GlassFx_Impl {
    fn Initialize(&self, ctx: Ref<ID2D1EffectContext>, graph: Ref<ID2D1TransformGraph>) -> Result<()> {
        let (id, code) = self.shader();
        let code = code.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let ctx = ctx.ok()?;
        unsafe { ctx.LoadPixelShader(id, code)? };
        let me: ID2D1DrawTransform = ComObjectInterface::<ID2D1DrawTransform>::as_interface_ref(self).to_owned();
        let node: ID2D1TransformNode = me.cast()?;
        unsafe { graph.ok()?.SetSingleTransformNode(&node) }
    }
    fn PrepareForRender(&self, _change: D2D1_CHANGE_TYPE) -> Result<()> {
        let c = constants(self.scales.get(), &self.look.get());
        let lens = self.lens.get();
        let bytes: Vec<u8> = c.iter().chain(lens.iter().flatten()).flat_map(|v| v.to_le_bytes()).collect();
        match self.info.borrow().as_ref() {
            Some(i) => unsafe { i.SetPixelShaderConstantBuffer(&bytes) },
            None => Ok(()),
        }
    }
    fn SetGraph(&self, _graph: Ref<ID2D1TransformGraph>) -> Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
}

impl ID2D1TransformNode_Impl for GlassFx_Impl {
    fn GetInputCount(&self) -> u32 {
        self.inputs()
    }
}

impl ID2D1Transform_Impl for GlassFx_Impl {
    fn MapOutputRectToInputRects(&self, out: *const RECT, inputs: *mut RECT, count: u32) -> Result<()> {
        if out.is_null() || inputs.is_null() || count != self.inputs() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            let o = *out;
            let k = self.reach();
            // (the blurred picture further round, as far as the bends reach; the others just where the output is)
            let far = RECT {
                left: o.left.saturating_sub(k),
                top: o.top.saturating_sub(k),
                right: o.right.saturating_add(k),
                bottom: o.bottom.saturating_add(k),
            };
            // (p627: the lens has two blurred pictures)
            let blurred = if self.lens.get().is_some() { 2 } else { 1 };
            for i in 0..count as usize {
                *inputs.add(i) = if i < blurred || i == 3 { far } else { o };
            }
        }
        Ok(())
    }
    fn MapInputRectsToOutputRect(
        &self,
        inputs: *const RECT,
        _opaque: *const RECT,
        count: u32,
        out: *mut RECT,
        out_opaque: *mut RECT,
    ) -> Result<()> {
        if inputs.is_null() || out.is_null() || out_opaque.is_null() || count != self.inputs() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            // (the glass is as big as its bend map; nothing of it is known to be opaque)
            *out = *inputs.add(if self.lens.get().is_some() { 2 } else { 1 });
            *out_opaque = RECT::default();
        }
        Ok(())
    }
    fn MapInvalidRect(&self, index: u32, rect: &RECT) -> Result<RECT> {
        let k = if index == 0 || (index != 2 && self.lens.get().is_some()) { self.reach() } else { 0 };
        Ok(RECT {
            left: rect.left.saturating_sub(k),
            top: rect.top.saturating_sub(k),
            right: rect.right.saturating_add(k),
            bottom: rect.bottom.saturating_add(k),
        })
    }
}

impl ID2D1DrawTransform_Impl for GlassFx_Impl {
    fn SetDrawInfo(&self, info: Ref<ID2D1DrawInfo>) -> Result<()> {
        let info = info.ok()?.clone();
        unsafe {
            info.SetPixelShader(self.shader().0, D2D1_PIXEL_OPTIONS_NONE)?;
            // (the blurred picture is sampled between pixels, so the bend is smooth)
            // (p627: but not the lens' ruler: each pixel reads just its own place there)
            let ruler = if self.lens.get().is_some() { 2 } else { 3 };
            for i in 0..self.inputs() {
                let filter = if i == ruler { D2D1_FILTER_MIN_MAG_MIP_POINT } else { D2D1_FILTER_MIN_MAG_MIP_LINEAR };
                info.SetInputDescription(i, D2D1_INPUT_DESCRIPTION { filter, levelOfDetailCount: 0 })?;
            }
        }
        *self.info.borrow_mut() = Some(info);
        Ok(())
    }
}

fn blank(lens: Option<[f32; 16]>) -> IUnknown {
    let (scales, look, lens) = (Cell::new([0.0, 0.0, 0.0, 1.0]), Cell::new(LOOK_PLAIN), Cell::new(lens));
    GlassFx { info: RefCell::new(None), scales, look, lens }.into()
}

unsafe extern "system" fn create(out: windows::core::OutRef<IUnknown>) -> HRESULT {
    out.write(Some(blank(None))).into()
}

unsafe extern "system" fn create_lens(out: windows::core::OutRef<IUnknown>) -> HRESULT {
    out.write(Some(blank(Some([1.0; 16])))).into()
}

unsafe extern "system" fn set_lens(effect: Ref<IUnknown>, data: *const u8, size: u32) -> HRESULT {
    if data.is_null() || size != 64 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    let mut v = [0f32; 16];
    for (i, c) in v.iter_mut().enumerate() {
        let b = unsafe { std::slice::from_raw_parts(data.add(i * 4), 4) };
        *c = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    this.lens.set(Some(v));
    HRESULT(0)
}

unsafe extern "system" fn get_lens(effect: Ref<IUnknown>, data: *mut u8, size: u32, actual: *mut u32) -> HRESULT {
    if !actual.is_null() {
        unsafe { *actual = 64 };
    }
    if data.is_null() {
        return HRESULT(0);
    }
    if size < 64 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    for (i, c) in this.lens.get().unwrap_or([1.0; 16]).iter().enumerate() {
        let b = c.to_le_bytes();
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), data.add(i * 4), 4) };
    }
    HRESULT(0)
}

/// p560: the colour as it comes (no change).
const LOOK_PLAIN: [f32; 20] =
    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];

unsafe extern "system" fn set_look(effect: Ref<IUnknown>, data: *const u8, size: u32) -> HRESULT {
    if data.is_null() || size != 80 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    let mut v = [0f32; 20];
    for (i, c) in v.iter_mut().enumerate() {
        let b = unsafe { std::slice::from_raw_parts(data.add(i * 4), 4) };
        *c = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    this.look.set(v);
    HRESULT(0)
}

unsafe extern "system" fn get_look(effect: Ref<IUnknown>, data: *mut u8, size: u32, actual: *mut u32) -> HRESULT {
    if !actual.is_null() {
        unsafe { *actual = 80 };
    }
    if data.is_null() {
        return HRESULT(0);
    }
    if size < 80 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    for (i, c) in this.look.get().iter().enumerate() {
        let b = c.to_le_bytes();
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), data.add(i * 4), 4) };
    }
    HRESULT(0)
}

unsafe extern "system" fn set_scales(effect: Ref<IUnknown>, data: *const u8, size: u32) -> HRESULT {
    if data.is_null() || size != 16 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    let mut v = [0f32; 4];
    for (i, c) in v.iter_mut().enumerate() {
        let b = unsafe { std::slice::from_raw_parts(data.add(i * 4), 4) };
        *c = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    this.scales.set(v);
    HRESULT(0)
}

unsafe extern "system" fn get_scales(effect: Ref<IUnknown>, data: *mut u8, size: u32, actual: *mut u32) -> HRESULT {
    if !actual.is_null() {
        unsafe { *actual = 16 };
    }
    if data.is_null() {
        return HRESULT(0);
    }
    if size < 16 {
        return E_INVALIDARG;
    }
    let Ok(fx) = effect.ok() else { return E_INVALIDARG };
    let Ok(imp) = fx.cast::<ID2D1EffectImpl>() else { return E_INVALIDARG };
    let this: &GlassFx = unsafe { windows::core::AsImpl::<GlassFx>::as_impl(&imp) };
    for (i, c) in this.scales.get().iter().enumerate() {
        let b = c.to_le_bytes();
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), data.add(i * 4), 4) };
    }
    HRESULT(0)
}

/// The one-pass glass on this device context (registered with its factory the first time), or None when this PC cannot make it.
pub fn make(factory: &ID2D1Factory1, dc: &ID2D1DeviceContext) -> Option<ID2D1Effect> {
    bytecode()?;
    unsafe {
        let xml: Vec<u16> = XML.encode_utf16().chain(std::iter::once(0)).collect();
        let bindings = [
            D2D1_PROPERTY_BINDING {
                propertyName: w!("Scales"),
                setFunction: Some(set_scales),
                getFunction: Some(get_scales),
            },
            // p560: the colour too
            D2D1_PROPERTY_BINDING {
                propertyName: w!("Look"),
                setFunction: Some(set_look),
                getFunction: Some(get_look),
            },
        ];
        if let Err(e) = factory.RegisterEffectFromString(
            &CLSID_GLASSFX,
            windows::core::PCWSTR(xml.as_ptr()),
            Some(&bindings),
            Some(create),
        ) {
            crate::log!("glass shader: could not be registered ({e})");
            return None;
        }
        match dc.CreateEffect(&CLSID_GLASSFX) {
            Ok(e) => {
                crate::log!("glass shader: ready (the glass and its colour are drawn in one pass)");
                Some(e)
            }
            Err(e) => {
                crate::log!("glass shader: could not be made ({e})");
                None
            }
        }
    }
}

/// p627: the lens glass on this device context, or None when this PC cannot make it (the glass is then bent by a map, as before).
pub fn make_lens(factory: &ID2D1Factory1, dc: &ID2D1DeviceContext) -> Option<ID2D1Effect> {
    lens_bytecode()?;
    let ones = ["1.0"; 16].join(", ");
    let more = format!(
        "<Property name='Lens' type='matrix4x4'><Property name='DisplayName' type='string' value='Lens'/>\
         <Property name='Default' type='matrix4x4' value='({ones})'/></Property></Effect>"
    );
    let xml: Vec<u16> = XML
        .replace("</Effect>", &more)
        .replace("</Inputs>", "<Input name='Sharp'/></Inputs>")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let bindings = [
        D2D1_PROPERTY_BINDING {
            propertyName: w!("Scales"),
            setFunction: Some(set_scales),
            getFunction: Some(get_scales),
        },
        D2D1_PROPERTY_BINDING { propertyName: w!("Look"), setFunction: Some(set_look), getFunction: Some(get_look) },
        D2D1_PROPERTY_BINDING { propertyName: w!("Lens"), setFunction: Some(set_lens), getFunction: Some(get_lens) },
    ];
    let made = unsafe {
        factory
            .RegisterEffectFromString(
                &CLSID_LENSFX,
                windows::core::PCWSTR(xml.as_ptr()),
                Some(&bindings),
                Some(create_lens),
            )
            .and_then(|_| dc.CreateEffect(&CLSID_LENSFX))
    };
    match made {
        Ok(e) => {
            crate::log!("glass shader: the launcher's lens is ready");
            Some(e)
        }
        Err(e) => {
            crate::log!("glass shader: the launcher's lens could not be made ({e})");
            None
        }
    }
}

/// p627: the piece the lens is worked out for.
pub fn set_lens_on(fx: &ID2D1Effect, lens: &Lens) {
    let bytes: Vec<u8> = lens.numbers().iter().flat_map(|v| v.to_le_bytes()).collect();
    unsafe {
        let _ = fx.SetValue(2, D2D1_PROPERTY_TYPE_MATRIX_4X4, &bytes);
    }
}

/// p560: sets the glass's colour (the 20 numbers of Direct2D's colour matrix, as bytes).
pub fn set_look_on(fx: &ID2D1Effect, look: &[u8]) {
    if look.len() == 80 {
        unsafe {
            let _ = fx.SetValue(1, D2D1_PROPERTY_TYPE_MATRIX_5X4, look);
        }
    }
}

/// Sets how far the three bends reach (red, green, blue; pixels at full strength), whether only the first is used, and whether
/// there is frost to lay over. (p633: and whether the map shades instead of bending, see `constants`.)
pub fn set_scales_on(fx: &ID2D1Effect, s: [f32; 3], single: bool, frost: bool, shade: bool) {
    let v = [s[0], s[1], s[2], f32::from(u8::from(single) + 2 * u8::from(frost) + 4 * u8::from(shade))];
    let mut bytes = [0u8; 16];
    for (b, x) in bytes.chunks_exact_mut(4).zip(v) {
        b.copy_from_slice(&x.to_le_bytes());
    }
    unsafe {
        let _ = fx.SetValue(0, D2D1_PROPERTY_TYPE_VECTOR4, &bytes);
    }
}

/// The map's middle: a pixel that looks right under itself (exactly what the shader takes off).
#[cfg(test)]
pub const MIDDLE: u16 = 32768;

#[cfg(test)]
mod tests {
    use super::*;

    /// The colour as 612 worked it out: without its transparency, through the whole matrix, held between 0 and 1, put back.
    fn before(p: [f32; 4], m: &[f32; 20]) -> [f32; 4] {
        let s = [0, 1, 2].map(|i| p[i] / p[3].max(0.00001));
        let o = [0, 1, 2, 3]
            .map(|c| (s[0] * m[c] + s[1] * m[4 + c] + s[2] * m[8 + c] + p[3] * m[12 + c] + m[16 + c]).clamp(0.0, 1.0));
        [o[0] * o[3], o[1] * o[3], o[2] * o[3], o[3]]
    }

    /// The same as the shader works it out now.
    fn now(p: [f32; 4], c: &[f32; 20]) -> [f32; 4] {
        // (p628: on the grey glass held in range only after the grey)
        let (lo, hi) = (-c[18] * p[3], (1.0 + c[18]) * p[3]);
        let d = |i: usize| (p[0] * c[i] + p[1] * c[i + 1] + p[2] * c[i + 2]).clamp(lo, hi);
        [d(4), d(8), d(12), p[3]]
    }

    /// p634: the menus' light sheet gives Apple's colours (what is behind, softened, and what its menu shows there: three pictures of it), and the
    /// dark one stays dark over anything.
    #[test]
    fn the_menus_sheets_are_apples() {
        for (behind, apple) in [
            ([239.0f32, 235.0, 234.0], [253.0f32, 243.0, 246.0]),
            ([188.0, 164.0, 141.0], [243.0, 219.0, 200.0]),
            ([152.0, 126.0, 107.0], [225.0, 200.0, 185.0]),
            ([53.0, 57.0, 77.0], [165.0, 167.0, 186.0]),
            ([72.0, 20.0, 149.0], [189.0, 140.0, 255.0]),
        ] {
            let c = seen(behind.map(|v| v / 255.0), SHEET_LIGHT.0).map(|v| v * 255.0);
            assert!(c.iter().zip(apple).all(|(a, b)| (a - b).abs() < 13.0), "{behind:?}: {c:?}, not {apple:?}");
        }
        for v in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let c = seen([v; 3], SHEET_DARK.0);
            assert!((0.18..0.60).contains(&c[0]), "{v}: {c:?}");
        }
    }

    /// p627: the lens' shape is the outline everything else is drawn with, to a hundredth of a pixel, and its colour the other shader's.
    #[test]
    fn the_lens_has_the_shape_the_glass_is_drawn_with() {
        // (`HLSL_LENS`, line by line)
        let shape = |c: &[f32; 16], x: f32, y: f32| {
            let (ax, ay) = (x.abs() - c[2], y.abs() - c[3]);
            let mut deep = c[4] - ax.max(ay);
            let mut v = if ax > ay { (1.0, 0.0) } else { (0.0, 1.0) };
            if ax.min(ay) > 0.0 {
                let far = ax.hypot(ay);
                (v, deep) = ((ax, ay), c[4] - far);
                if c[5] > 2.001 {
                    let (ux, uy) = ((ax / c[4]).max(1e-4), (ay / c[4]).max(1e-4));
                    v = (ux.powf(c[5] - 1.0), uy.powf(c[5] - 1.0));
                    deep = far * ((v.0 * ux + v.1 * uy).powf(-1.0 / c[5]) - 1.0);
                }
            }
            if c[12] != 0.0 {
                let w = if c[12] > 0.0 { (ax, v.1) } else { (ay, v.0) };
                let g = ((c[4] - w.0) * c[13] - 11.961_36).min(30.0).exp2();
                deep -= c[12].abs() * g / ((g + 1.0) * (g + 1.0)) * w.1 / v.0.hypot(v.1);
            }
            // (and where the shader takes its short way, the glass is as deep as it takes it to be)
            assert!(
                ax.max(ay) > c[14] || ax.min(ay) > 0.0 || (1.0 - deep * c[7] <= 0.0 && (deep - c[8]) * c[9] >= 1.0)
            );
            -deep
        };
        for (w, h, rad) in
            [(389.0, 69.0, 34.5), (389.0, 400.0, 25.0), (110.0, 33.4, 16.7), (60.0, 60.0, 30.0), (200.0, 80.0, 30.0)]
        {
            let of = Lens {
                mid: (0.0, 0.0),
                half: (w * 0.5, h * 0.5),
                rad,
                turn: 60.0,
                band: 11.0,
                blur: (4.0, 27.0),
                foot: 1.0,
                thin: 0.0,
                clear: 0.0,
                near: 0.0,
            };
            // (p635: Siri's panel tells the shader how deep the picture shows as it is where the others say how clear their foot is)
            let siri = Lens { near: 11.0, ..of }.numbers();
            assert!((siri[15] + 1.0 / 11.0).abs() < 1e-6 && siri[..15] == of.numbers()[..15]);
            // (p632: a piece on its way in or out may be next to nothing: that stopped the app)
            for thin in [0.0, 0.3, 1.9] {
                let gone = Lens { half: (w * 0.5, thin * 0.5), rad: thin, ..of };
                assert!(gone.numbers().iter().all(|v| v.is_finite()));
            }
            let c = of.numbers();
            assert!(c.iter().all(|v| v.is_finite()) && c[6] + c[4] <= w.min(h) * 0.5 && c[9] > 0.0);
            let (p, n) = crate::gfx::smooth_corner_shape(rad, w.min(h) * 0.5, crate::gfx::SMOOTHING);
            for i in 0..=60 {
                for j in 0..=60 {
                    let (x, y) = ((i as f32 / 60.0 - 0.5) * w * 1.02, (j as f32 / 60.0 - 0.5) * h * 1.02);
                    let want = crate::gfx::smooth_rr_dist(x, y, w * 0.5, h * 0.5, p, n).0;
                    let got = shape(&c, x, y);
                    assert!((got - want).abs() < 0.01, "{w} x {h}, {x} {y}: {got} {want}");
                }
            }
        }
        let code = lens_code();
        assert!(code.contains("float heavy") && code.trim_end().ends_with("return o * map.b;\n}"));
        assert_eq!(code.matches("knee").count(), HLSL.matches("knee").count());
    }

    #[test]
    fn the_shorter_sum_gives_the_same_colour() {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let mut worst = 0f32;
        for _ in 0..200_000 {
            let bytes =
                crate::glasscap::look_bytes(1.0 + rnd(), 360.0 * rnd(), rnd() * f32::from(u8::from(rnd() > 0.5)));
            let mut m = [0f32; 20];
            for (v, b) in m.iter_mut().zip(bytes.chunks_exact(4)) {
                *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            let a = if rnd() > 0.3 { 1.0 } else { 0.01 + 0.99 * rnd() };
            let p = [rnd() * a, rnd() * a, rnd() * a, a];
            let c = constants([1.0, 2.0, 3.0, 0.0], &m);
            for (x, y) in before(p, &m).iter().zip(now(p, &c)) {
                worst = worst.max((x - y).abs());
            }
        }
        // (a hundredth of the smallest step a screen can show)
        assert!(worst < 0.01 / 255.0, "{worst}");
    }

    /// p620: how bright a spot of the glass is once its range has moved, as the shader works it out (`press`, `lift`: how much of it,
    /// for white words and for dark ones).
    fn shifted(y: f32, press: f32, lift: f32) -> f32 {
        // (p625: 0.40, as in the shader since 621; this said 0.32)
        let over = (y - 0.40).max(0.0);
        let low = y - press * (over - 0.14 * (1.0 - (-over / 0.14).exp()));
        let under = (0.64 - low).max(0.0);
        low + lift * (under - 0.14 * (1.0 - (-under / 0.14).exp()))
    }

    #[test]
    fn words_can_be_read_on_any_part_of_the_glass() {
        let lin = |v: f32| if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let contrast = |a: f32, b: f32| (lin(a.max(b)) + 0.05) / (lin(a.min(b)) + 0.05);
        let (mut white, mut dark) = (f32::MAX, f32::MAX);
        let mut last = (0.0, 0.0);
        for i in 0..=1000 {
            let y = i as f32 / 1000.0;
            let (w, d) = (shifted(y, 1.0, 0.0), shifted(y, 0.0, 1.0));
            // (it keeps its order: what was brighter still is)
            assert!(w >= last.0 && d >= last.1, "{y}");
            last = (w, d);
            white = white.min(contrast(1.0, w));
            dark = dark.min(contrast(0.07, d));
            // (where the words can be read as it is, the glass stays as it is)
            assert!(y > 0.40 || w == y);
            assert!(y < 0.64 || (d - y).abs() < 1e-6);
            // (never past either end on the way from one to the other)
            for k in 0..=10 {
                let k = k as f32 / 10.0;
                assert!((0.0..=1.0).contains(&shifted(y, 1.0 - k, k)));
            }
        }
        // (white words: 3.4 to 1 by the glass alone, on its very lightest spots, and their own soft shade on top of that)
        assert!(HLSL.contains("max(y - 0.40, 0.0)") && white >= 3.4 && dark >= 4.5, "{white} {dark}");
    }

    /// p627: what the grey glass is over `behind` (0 - 255), as the shader works it out.
    fn grey_over(behind: [f32; 3]) -> [f32; 3] {
        let mut look = crate::glasscap::look_bytes(1.8, 0.0, 0.0);
        shift_look(&mut look, 0.0);
        grey_look(&mut look, GREY.0, GREY.1);
        let mut m = [0f32; 20];
        for (v, b) in m.iter_mut().zip(look.chunks_exact(4)) {
            *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        let c = constants([1.0, 2.0, 3.0, 0.0], &m);
        assert_eq!(c[18], 1.0);
        let o = now([behind[0] / 255.0, behind[1] / 255.0, behind[2] / 255.0, 1.0], &c);
        let o = [o[0], o[1], o[2]].map(|v| (v + (c[17] - v) * c[16]).clamp(0.0, 1.0));
        let y = o[0] * 0.2126 + o[1] * 0.7152 + o[2] * 0.0722;
        let low = shifted(y, c[11], c[15]);
        o.map(|v| v * low / y.max(0.0001) * 255.0)
    }

    /// p627: Apple's grey tint, against its own pictures: what was behind the glass, and what the glass came out as there.
    #[test]
    fn the_grey_tint_is_apples() {
        let pictures = [
            // p629: its own screenshots of macOS 27, pixel for pixel: from a dark brown to a nearly white wallpaper
            ([93.0, 81.0, 76.0], [94.0, 80.0, 75.0], 4.0),
            ([156.0, 147.0, 145.0], [130.0, 120.0, 118.0], 4.0),
            ([181.0, 172.0, 164.0], [146.0, 138.0, 130.0], 4.0),
            ([203.0, 195.0, 192.0], [160.0, 151.0, 147.0], 4.0),
            ([228.0, 228.0, 231.0], [172.0, 172.0, 175.0], 4.0),
            ([241.0, 233.0, 227.0], [182.0, 173.0, 166.0], 4.0),
            // a dark blue and a mid blue wallpaper, black (photographs and other people's pictures of macOS 26)
            ([36.0, 86.0, 134.0], [33.0, 93.0, 151.0], 13.0),
            ([57.0, 109.0, 158.0], [53.0, 111.0, 165.0], 11.0),
            ([13.0, 13.0, 13.0], [42.0, 42.0, 42.0], 3.0),
            // p628: a yellow desktop, photographed: a golden brown there
            ([187.0, 165.0, 62.0], [157.0, 127.0, 20.0], 15.0),
        ];
        for (behind, apple, near) in pictures {
            let ours = grey_over(behind);
            assert!(ours.iter().zip(apple).all(|(a, b)| (a - b).abs() <= near), "{behind:?}: {ours:?}, not {apple:?}");
            // (and what the rims take their colour from is the same)
            let seen = seen(behind.map(|v| v / 255.0), GREY.0);
            assert!(ours.iter().zip(seen).all(|(a, b)| (a - b * 255.0).abs() <= 1.5), "{behind:?}: {ours:?}, {seen:?}");
        }
        // p629: over a screen of plain yellow a light gold (it was mustard), over white a light grey (it was a middling one)
        let gold = grey_over([255.0, 220.0, 0.0]);
        assert!(gold[2] < 1.0 && gold[1] / gold[0] < 220.0 / 255.0 && gold[0] > 200.0, "{gold:?}");
        assert!(grey_over([255.0; 3])[1] > 180.0);
        // always there: over black it is a grey of its own
        assert!(grey_over([0.0; 3])[1] > 30.0);
        // one straight line: what is a step lighter behind it is three fifths of a step lighter in the glass, however light it is
        for i in 1..=255 {
            let step = grey_over([i as f32; 3])[1] - grey_over([i as f32 - 1.0; 3])[1];
            assert!((step - (1.0 - GREY.0)).abs() < 0.01, "{i}: {step}");
        }
        // (where there is no live glass at all, white words are read on a plain dark grey)
        let lin = |v: f32| if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        // (a list of small words over a page of plain white can still be read: 2.9 to 1)
        let list = seen([1.0; 3], GREY_LIST)[1];
        assert!(1.05 / (lin(list) + 0.05) > 2.9 && list < seen([1.0; 3], GREY.0)[1], "{list}");
        for i in 0..=255 {
            let safe = i as f32 / 255.0 * (1.0 - GREY_SAFE.0) + GREY_SAFE.0 * GREY_SAFE.1;
            assert!(1.05 / (lin(safe) + 0.05) >= 3.0, "{i}: {safe}");
        }
    }

    /// p627: the Liquid Glass slider's tint on top of the grey one is the same as the two one after the other.
    #[test]
    fn two_tints_are_one() {
        for (a, b) in [((0.35, 0.376), (0.0, 0.0)), ((0.35, 0.376), (0.52, 0.09)), ((0.0, 0.0), (0.26, 0.9))] {
            let (k, t) = both_tints(a, b);
            for v in [0.0f32, 0.3, 1.0] {
                let one = v + (a.1 - v) * a.0;
                let two = one + (b.1 - one) * b.0;
                assert!((v + (t - v) * k - two).abs() < 1e-5, "{a:?} {b:?} {v}");
            }
        }
        assert_eq!(both_tints((0.0, 0.5), (0.0, 0.5)), (0.0, 0.0));
    }

    #[test]
    fn the_range_travels_in_the_colours_last_row() {
        let mut look = crate::glasscap::look_bytes(1.4, 0.0, 0.0);
        let read = |b: &[u8]| {
            let mut m = [0f32; 20];
            for (v, b) in m.iter_mut().zip(b.chunks_exact(4)) {
                *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            m
        };
        let plain = constants([1.0, 2.0, 3.0, 2.0], &read(&look));
        assert_eq!((plain[11], plain[15]), (0.0, 0.0));
        shift_look(&mut look, 0.25);
        let moved = constants([1.0, 2.0, 3.0, 2.0], &read(&look));
        assert_eq!((moved[11], moved[15]), (0.75, 0.25));
        // (nothing else of it changed)
        assert!((0..20).filter(|i| ![11, 15].contains(i)).all(|i| plain[i] == moved[i]));
        // p622: nor does the tint of the Liquid Glass slider touch the rest
        assert_eq!((plain[16], plain[17]), (0.0, 0.0));
        veil_look(&mut look, 0.26, 0.975);
        let tinted = constants([1.0, 2.0, 3.0, 2.0], &read(&look));
        assert_eq!((tinted[16], tinted[17]), (0.26, 0.975));
        assert!((0..16).all(|i| tinted[i] == moved[i]));
    }

    /// p636: the Droppy look's glass is lighter than what is behind it, and is not taken for the grey glass.
    #[test]
    fn a_lifted_glass_is_lighter_and_never_grey() {
        for lift in [0.0, 0.13, 0.15, 3.0] {
            let mut look = crate::glasscap::look_bytes(1.15, 0.0, 0.0);
            lift_look(&mut look, lift);
            let mut m = [0f32; 20];
            for (v, b) in m.iter_mut().zip(look.chunks_exact(4)) {
                *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            let c = constants([1.0, 2.0, 3.0, 2.0], &m);
            assert_eq!(c[18], 0.0);
            // what the shader makes of a spot of the glass
            let seen = |v: f32| (v + (c[17] - v) * c[16]).clamp(0.0, 1.0);
            assert!((seen(0.0) - lift.min(0.15)).abs() < 0.001);
            assert!(seen(0.84) >= 0.84 * 0.92 && seen(0.3) > seen(0.1));
        }
    }

    /// p622: the tint is the same with Direct2D's own colour matrix as with the one-pass shader.
    #[test]
    fn the_tint_is_the_same_either_way() {
        let read = |b: &[u8]| {
            let mut m = [0f32; 20];
            for (v, b) in m.iter_mut().zip(b.chunks_exact(4)) {
                *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            m
        };
        for (amount, tone) in [(0.0, 0.5), (0.26, 0.975), (0.52, 0.09)] {
            let look = crate::glasscap::look_bytes(1.0, 0.0, 0.0);
            let mut one = look.clone();
            veil_look(&mut one, amount, tone);
            let mut plain = look.clone();
            veil_plain(&mut plain, amount, tone);
            let c = constants([1.0, 2.0, 3.0, 0.0], &read(&one));
            for p in [[0.2, 0.6, 0.9, 1.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]] {
                let o = now(p, &c);
                let b = before(p, &read(&plain));
                for i in 0..3 {
                    let a = o[i] + (o[3] * c[17] - o[i]) * c[16];
                    assert!((a - b[i]).abs() < 0.002, "{amount} {tone}: {a} {}", b[i]);
                }
            }
        }
    }

    #[test]
    fn the_colours_part_only_when_they_reach_differently() {
        let c = |s| constants(s, &LOOK_PLAIN)[3];
        assert_eq!(c([5.0, 6.0, 7.0, 0.0]), 1.0);
        assert_eq!(c([5.0, 6.0, 7.0, 1.0]), 0.0);
        assert_eq!(c([5.0, 5.0, 5.0, 2.0]), 0.0);
        assert_eq!(constants([5.0, 6.0, 7.0, 2.0], &LOOK_PLAIN)[7], 1.0);
        assert_eq!(constants([5.0, 6.0, 7.0, 1.0], &LOOK_PLAIN)[7], 0.0);
    }
}
