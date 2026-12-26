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

/// The shader: input 0 the blurred picture (sampled where the bend says), 1 the bend (how far each pixel looks: red across, green
/// down, 0.5 = not at all), 2 the frost, 3 the glass's shape. `scales`: how far the red, green and blue bends reach (pixels at
/// full strength), and 1 in the last place for a single bend (all three colours together, lighter mode).
const HLSL: &str = r#"
Texture2D InputTexture0 : register(t0);
SamplerState InputSampler0 : register(s0);
Texture2D InputTexture1 : register(t1);
SamplerState InputSampler1 : register(s1);
Texture2D InputTexture2 : register(t2);
SamplerState InputSampler2 : register(s2);
Texture2D InputTexture3 : register(t3);
SamplerState InputSampler3 : register(s3);
cbuffer constants : register(b0) { float4 scales; float4 m0; float4 m1; float4 m2; float4 m3; float4 m4; float4 tone; };

// p560: the colour too: the glass's colour (richer colours, and its tint) is worked out here instead of in a pass of its
// own, the same sum Direct2D's colour matrix does, on the colours without their transparency, then put back.
float4 look(float4 p)
{
    float3 s = p.rgb / max(p.a, 0.00001);
    float4 o = saturate(s.r * m0 + s.g * m1 + s.b * m2 + p.a * m3 + m4);
    return float4(o.rgb * o.a, o.a);
}
// what is bright behind the glass is rolled off (dark stays as it is), so white words on it stay easy to read: the brightness
// past `tone.x` is turned down, bending in over `tone.y` and even from there, so light and dark behind still differ, and the
// colour keeps its strength (a blue sky comes out a deeper blue, not a greyer one)
// (tone: where it starts, how long it bends, how much is taken off from there, how strong the colour stays; start 2: not at all)
float4 soften(float4 p)
{
    float y = dot(p.rgb, float3(0.2126, 0.7152, 0.0722));
    float a = max(p.a, 0.00001);
    float over = max(y / a - tone.x, 0.0);
    float bend = min(over, tone.y);
    float to = y - tone.z * (bend * bend / (2.0 * tone.y) + over - bend) * a;
    float k = lerp(to / max(y, 0.00001), 1.0, tone.w);
    return float4(clamp(to + (p.rgb - y) * k, 0.0, p.a), p.a);
}
float4 main(float4 pos : SV_POSITION, float4 scene : SCENE_POSITION, float4 uv0 : TEXCOORD0, float4 uv1 : TEXCOORD1,
            float4 uv2 : TEXCOORD2, float4 uv3 : TEXCOORD3) : SV_Target
{
    float2 off = InputTexture1.Sample(InputSampler1, uv1.xy).rg - 0.5;
    float4 r = look(InputTexture0.Sample(InputSampler0, uv0.xy + off * scales.x * uv0.zw));
    float4 bent = r;
    [branch] if (scales.w < 0.5)
    {
        float4 g = look(InputTexture0.Sample(InputSampler0, uv0.xy + off * scales.y * uv0.zw));
        float4 b = look(InputTexture0.Sample(InputSampler0, uv0.xy + off * scales.z * uv0.zw));
        bent = float4(r.r, g.g, b.b, (r.a + g.a + b.a) / 3.0);
    }
    float4 f = InputTexture2.Sample(InputSampler2, uv2.xy);
    float4 o = soften(f + bent * (1.0 - f.a));
    return o * InputTexture3.Sample(InputSampler3, uv3.xy).a;
}
"#;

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
<Input name='Mask'/>\
</Inputs>\
<Property name='Scales' type='vector4'>\
<Property name='DisplayName' type='string' value='Scales'/>\
<Property name='Default' type='vector4' value='(0.0, 0.0, 0.0, 1.0)'/>\
</Property>\
<Property name='Look' type='matrix5x4'>\
<Property name='DisplayName' type='string' value='Look'/>\
<Property name='Default' type='matrix5x4' value='(1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0)'/>\
</Property>\
<Property name='Tone' type='vector4'>\
<Property name='DisplayName' type='string' value='Tone'/>\
<Property name='Default' type='vector4' value='(2.0, 0.0, 1.0, 0.0)'/>\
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
    /// How bright light behind the glass is rolled off (see `tone_numbers`)
    tone: Cell<[f32; 4]>,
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
        let s = self.scales.get();
        // (p560: then the colour)
        let (look, tone) = (self.look.get(), self.tone.get());
        let bytes: Vec<u8> = s.iter().chain(look.iter()).chain(tone.iter()).flat_map(|v| v.to_le_bytes()).collect();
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
        4
    }
}

impl ID2D1Transform_Impl for GlassFx_Impl {
    fn MapOutputRectToInputRects(&self, out: *const RECT, inputs: *mut RECT, count: u32) -> Result<()> {
        if out.is_null() || inputs.is_null() || count != 4 {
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
            for i in 1..4 {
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
        if inputs.is_null() || out.is_null() || out_opaque.is_null() || count != 4 {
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
            for i in 0..4 {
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
    let fx: IUnknown = GlassFx {
        info: RefCell::new(None),
        scales: Cell::new([0.0, 0.0, 0.0, 1.0]),
        look: Cell::new(LOOK_PLAIN),
        tone: Cell::new(TONE_NONE),
    }
    .into();
    out.write(Some(fx)).into()
}

/// p560: the colour as it comes (no change).
const LOOK_PLAIN: [f32; 20] =
    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];

/// No rolling off.
const TONE_NONE: [f32; 4] = [2.0, 1.0, 0.0, 1.0];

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

unsafe extern "system" fn set_tone(effect: Ref<IUnknown>, data: *const u8, size: u32) -> HRESULT {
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
    this.tone.set(v);
    HRESULT(0)
}

unsafe extern "system" fn get_tone(effect: Ref<IUnknown>, data: *mut u8, size: u32, actual: *mut u32) -> HRESULT {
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
    for (i, c) in this.tone.get().iter().enumerate() {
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
            D2D1_PROPERTY_BINDING {
                propertyName: w!("Tone"),
                setFunction: Some(set_tone),
                getFunction: Some(get_tone),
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

/// Sets how far the three bends reach (red, green, blue; pixels at full strength) and whether only the first is used.
pub fn set_scales_on(fx: &ID2D1Effect, s: [f32; 3], single: bool) {
    let v = [s[0], s[1], s[2], if single { 1.0 } else { 0.0 }];
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    unsafe {
        let _ = fx.SetValue(0, D2D1_PROPERTY_TYPE_VECTOR4, &bytes);
    }
}

/// How strong a colour stays where its light is turned down (1: as strong as it was; a little over, as the same colour looks
/// paler when it is darker).
const TONE_COLOUR: f32 = 1.15;
/// Over how much brightness the turning down bends in, so no edge shows where it starts.
const TONE_BEND: f32 = 0.25;

/// How bright light behind the glass is turned down: brightness up to `start` stays as it is, white comes out at `white`, and
/// past the bend every step of light behind stays an even step on the glass. As the shader takes it.
pub fn tone_numbers(start: f32, white: f32) -> [f32; 4] {
    if white >= 1.0 || start >= white {
        return TONE_NONE;
    }
    [start, TONE_BEND, (1.0 - white) / (1.0 - start - TONE_BEND * 0.5), TONE_COLOUR]
}

/// The same curve for one brightness (for Direct2D's own effects, which take it as a table).
pub fn tone_at(t: &[f32; 4], y: f32) -> f32 {
    let over = (y - t[0]).max(0.0);
    let bend = over.min(t[1]);
    y - t[2] * (bend * bend / (2.0 * t[1]) + over - bend)
}

/// Sets how bright light is rolled off on the one-pass glass (`None`: not at all).
pub fn set_tone_on(fx: &ID2D1Effect, tone: Option<[f32; 4]>) {
    let bytes: Vec<u8> = tone.unwrap_or(TONE_NONE).iter().flat_map(|x| x.to_le_bytes()).collect();
    unsafe {
        let _ = fx.SetValue(2, D2D1_PROPERTY_TYPE_VECTOR4, &bytes);
    }
}
