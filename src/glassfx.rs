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
    float4 o = float4(clamp(c, 0.0, lim.rgb), lim.a);
    [branch] if (to_r.w > 0.0)
    {
        float4 f = InputTexture2.SampleLevel(InputSampler2, uv2.xy, 0);
        o = f + o * (1.0 - f.a);
    }
    [branch] if (veil.x > 0.0) { o.rgb = lerp(o.rgb, o.aaa * veil.y, veil.x); }
    [branch] if (to_g.w + to_b.w > 0.0)
    {
        float y = dot(o.rgb, float3(0.2126, 0.7152, 0.0722)) / max(o.a, 0.0001);
        float over = max(y - 0.40, 0.0);
        float low = y - to_g.w * (over - 0.14 * (1.0 - exp(-over / 0.14)));
        float under = max(0.64 - low, 0.0);
        float lift = to_b.w * (under - 0.14 * (1.0 - exp(-under / 0.14)));
        o.rgb = lerp(o.rgb * (low / max(y, 0.0001)), o.aaa, lift / max(1.0 - low, 0.0001));
    }
    [branch] if (veil.z > 0.0)
    {
        float y = dot(o.rgb, float3(0.2126, 0.7152, 0.0722)) / max(o.a, 0.0001);
        float u = saturate(1.0 - y * 2.5);
        o.rgb += o.a * veil.z * u * u;
    }
    return o * map.b;
}
"#;

/// What the shader is given: how far the colours reach (and whether they part at all), then what each colour is made of, from the
/// colour matrix as Direct2D has it (a row for each colour that comes in). `scales`' last place: 1 a single bend, + 2 frost.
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
    // (the matrix's last row adds nothing to the glass's colour: it carries the range, see `shift_look`)
    (c[11], c[15]) = (m[16], m[17]);
    (c[16], c[17]) = (m[18], m[19]);
    // (p624: and what its transparency would add to the red, always nothing: the grey over something dark, see `grey_look`)
    c[18] = m[12];
    c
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

/// p622: puts into the glass's colour (its bytes, see `set_look_on`) how much of it a plain tint covers (0 - 1) and how light that tint
/// is (0 black - 1 white).
pub fn veil_look(look: &mut [u8], amount: f32, tone: f32) {
    for (at, v) in [(72, amount.clamp(0.0, 1.0)), (76, tone.clamp(0.0, 1.0))] {
        if let Some(b) = look.get_mut(at..at + 4) {
            b.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// p624: puts into the glass's colour (its bytes, see `set_look_on`) the grey it keeps over something black (0 - 1), so its edge can
/// be seen there: less and less of it the lighter what is behind is, none from 40 % light on.
pub fn grey_look(look: &mut [u8], grey: f32) {
    if let Some(b) = look.get_mut(48..52) {
        b.copy_from_slice(&grey.clamp(0.0, 1.0).to_le_bytes());
    }
}

/// p622: the same tint worked into a colour matrix of Direct2D's own (for a PC without the one-pass shader).
pub fn veil_plain(look: &mut [u8], amount: f32, tone: f32) {
    let (k, add) = (1.0 - amount.clamp(0.0, 1.0), amount.clamp(0.0, 1.0) * tone.clamp(0.0, 1.0));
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
    CODE.get_or_init(|| unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errs: Option<ID3DBlob> = None;
        let r = D3DCompile(
            HLSL.as_ptr() as *const _,
            HLSL.len(),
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
    })
    .as_deref()
}

#[implement(ID2D1EffectImpl, ID2D1DrawTransform)]
struct GlassFx {
    info: RefCell<Option<ID2D1DrawInfo>>,
    scales: Cell<[f32; 4]>,
    /// p560: the glass's colour (Direct2D's colour matrix: 5 rows of 4)
    look: Cell<[f32; 20]>,
}

impl GlassFx {
    /// How far the bends reach at most (pixels), with a little to spare: the blurred picture is asked for that much further
    /// round each side.
    fn reach(&self) -> i32 {
        let s = self.scales.get();
        let m = s[0].abs().max(s[1].abs()).max(s[2].abs());
        (m * 0.5).ceil() as i32 + 2
    }
}

impl ID2D1EffectImpl_Impl for GlassFx_Impl {
    fn Initialize(&self, ctx: Ref<ID2D1EffectContext>, graph: Ref<ID2D1TransformGraph>) -> Result<()> {
        let code = bytecode().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let ctx = ctx.ok()?;
        unsafe { ctx.LoadPixelShader(&SHADER_ID, code)? };
        let me: ID2D1DrawTransform = ComObjectInterface::<ID2D1DrawTransform>::as_interface_ref(self).to_owned();
        let node: ID2D1TransformNode = me.cast()?;
        unsafe { graph.ok()?.SetSingleTransformNode(&node) }
    }
    fn PrepareForRender(&self, _change: D2D1_CHANGE_TYPE) -> Result<()> {
        let c = constants(self.scales.get(), &self.look.get());
        let mut bytes = [0u8; 80];
        for (b, v) in bytes.chunks_exact_mut(4).zip(c) {
            b.copy_from_slice(&v.to_le_bytes());
        }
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
        3
    }
}

impl ID2D1Transform_Impl for GlassFx_Impl {
    fn MapOutputRectToInputRects(&self, out: *const RECT, inputs: *mut RECT, count: u32) -> Result<()> {
        if out.is_null() || inputs.is_null() || count != 3 {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            let o = *out;
            let k = self.reach();
            // (the blurred picture further round, as far as the bends reach; the others just where the output is)
            *inputs = RECT {
                left: o.left.saturating_sub(k),
                top: o.top.saturating_sub(k),
                right: o.right.saturating_add(k),
                bottom: o.bottom.saturating_add(k),
            };
            for i in 1..3 {
                *inputs.add(i) = o;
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
        if inputs.is_null() || out.is_null() || out_opaque.is_null() || count != 3 {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            // (the glass is as big as its bend map; nothing of it is known to be opaque)
            *out = *inputs.add(1);
            *out_opaque = RECT::default();
        }
        Ok(())
    }
    fn MapInvalidRect(&self, index: u32, rect: &RECT) -> Result<RECT> {
        let k = if index == 0 { self.reach() } else { 0 };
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
            info.SetPixelShader(&SHADER_ID, D2D1_PIXEL_OPTIONS_NONE)?;
            // (the blurred picture is sampled between pixels, so the bend is smooth)
            for i in 0..3 {
                info.SetInputDescription(
                    i,
                    D2D1_INPUT_DESCRIPTION { filter: D2D1_FILTER_MIN_MAG_MIP_LINEAR, levelOfDetailCount: 0 },
                )?;
            }
        }
        *self.info.borrow_mut() = Some(info);
        Ok(())
    }
}

unsafe extern "system" fn create(out: windows::core::OutRef<IUnknown>) -> HRESULT {
    let fx: IUnknown =
        GlassFx { info: RefCell::new(None), scales: Cell::new([0.0, 0.0, 0.0, 1.0]), look: Cell::new(LOOK_PLAIN) }
            .into();
    out.write(Some(fx)).into()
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

/// p560: sets the glass's colour (the 20 numbers of Direct2D's colour matrix, as bytes).
pub fn set_look_on(fx: &ID2D1Effect, look: &[u8]) {
    if look.len() == 80 {
        unsafe {
            let _ = fx.SetValue(1, D2D1_PROPERTY_TYPE_MATRIX_5X4, look);
        }
    }
}

/// Sets how far the three bends reach (red, green, blue; pixels at full strength), whether only the first is used, and whether
/// there is frost to lay over.
pub fn set_scales_on(fx: &ID2D1Effect, s: [f32; 3], single: bool, frost: bool) {
    let v = [s[0], s[1], s[2], f32::from(u8::from(single)) + 2.0 * f32::from(u8::from(frost))];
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
        let d = |i: usize| (p[0] * c[i] + p[1] * c[i + 1] + p[2] * c[i + 2]).clamp(0.0, p[3]);
        [d(4), d(8), d(12), p[3]]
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
        let over = (y - 0.32).max(0.0);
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
            // (p624: with the grey the glass keeps over something dark)
            let grey = |v: f32| v + 0.155 * (1.0 - v * 2.5).max(0.0).powi(2);
            let (w, d) = (grey(shifted(y, 1.0, 0.0)), grey(shifted(y, 0.0, 1.0)));
            // (it keeps its order: what was brighter still is)
            assert!(w >= last.0 && d >= last.1, "{y}");
            last = (w, d);
            white = white.min(contrast(1.0, w));
            dark = dark.min(contrast(0.07, d));
            // (where the words can be read as it is, the glass stays as it is)
            assert!(y > 0.32 || w == grey(y));
            assert!(y < 0.64 || (d - y).abs() < 1e-6);
            // (never past either end on the way from one to the other)
            for k in 0..=10 {
                let k = k as f32 / 10.0;
                assert!((0.0..=1.0).contains(&shifted(y, 1.0 - k, k)));
            }
        }
        assert!(white >= 4.5 && dark >= 4.5, "{white} {dark}");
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
        // p624: nor does the grey over something dark, and without it there is none
        assert_eq!((plain[18], tinted[18]), (0.0, 0.0));
        grey_look(&mut look, 0.155);
        let grey = constants([1.0, 2.0, 3.0, 2.0], &read(&look));
        assert!(grey[18] == 0.155 && (0..18).all(|i| grey[i] == tinted[i]));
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
