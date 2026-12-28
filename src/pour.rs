//! p617: a window's picture pouring into its icon in the dock (the genie on a Mac): the picture lies on a fine net that is
//! bent into a funnel, drawn by a small program on the graphics card. Each point of the picture is worked out from as much of
//! the window as it covers, and the sides are soft, so nothing looks pixelated however far it is squeezed. (It used to be
//! made of slices of the window ten pixels tall, each in whole pixels: steps at the sides, and a coarse picture.)
//!
//! Inspired by how "macOS Minimize Animation" for Windhawk looks (Abdullah Masood and others, MIT); none of its code is here,
//! and nothing is put into other programs.

use std::sync::OnceLock;

use windows::core::{Result, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32_FLOAT, DXGI_SAMPLE_DESC,
};

use crate::anim::lerp;

/// The net's rows.
const ROWS: usize = 200;
/// Its corners: two for each row's edge, and as many rows' edges as rows and one.
const POINTS: usize = (ROWS + 1) * 2;

/// Where a window is and where it pours (pixels): its left, top, width and height; its icon's middle and size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way {
    pub from: (f32, f32, f32, f32),
    pub to: (f32, f32, f32),
}

/// How the window lies at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    way: Way,
    /// Its upper and its lower edge.
    pub top: f32,
    pub bottom: f32,
    /// How far the funnel has closed, and how much of the way is done where there is no room for one.
    bend: f32,
    plain: Option<f32>,
    /// How solid it is.
    pub fade: f32,
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

impl Way {
    /// The window `t` of the way in (0: where it was, 1: all of it in the icon). As on a Mac its lower edge runs ahead into
    /// the icon while the sides close to a funnel; then the rest slides down through it.
    pub fn at(&self, t: f32) -> Shape {
        let (_, y, _, h) = self.from;
        let (_, ty, s) = self.to;
        // (an icon beside or above the window: no room for a funnel; it only shrinks into it)
        let plain = (ty - 0.45 * s - y < 0.35 * h).then(|| smooth(t));
        let (lead, rest) = match plain {
            Some(p) => (p, p),
            None => (smooth(t / 0.42), smooth((t - 0.16) / 0.84)),
        };
        Shape {
            way: *self,
            top: lerp(y, ty - 0.30 * s, rest),
            bottom: lerp(y + h, ty + 0.30 * s, lead),
            bend: smooth(t / 0.46),
            plain,
            fade: 1.0 - smooth((t - 0.90) / 0.10),
        }
    }
}

impl Shape {
    /// The left and the right side at the height `y`.
    pub fn sides(&self, y: f32) -> (f32, f32) {
        let (fx, fy, fw, _) = self.way.from;
        let (tx, ty, s) = self.way.to;
        let k = match self.plain {
            Some(p) => p,
            // (straight down out of the window, round into the icon, straight into it)
            None => self.bend * smooth((y - fy) / (ty - 0.45 * s - fy).max(1.0)),
        };
        (lerp(fx, tx - 0.42 * s, k), lerp(fx + fw, tx + 0.42 * s, k))
    }

    /// The height at which the part `v` of the window (0 its top, 1 its bottom) lies.
    #[cfg(test)]
    pub fn height(&self, v: f32) -> f32 {
        lerp(self.top, self.bottom, v)
    }
}

const HLSL: &str = "
cbuffer Say : register(b0) { float2 view; float fade; float round_; float2 size; float2 spare; };
Texture2D pic : register(t0);
SamplerState how : register(s0);
struct P { float4 at : SV_Position; float3 side : TEXCOORD0; };
P vs(float2 at : POSITION, float3 side : TEXCOORD0) {
    P p;
    p.at = float4(at.x * view.x - 1.0, 1.0 - at.y * view.y, 0.0, 1.0);
    p.side = side;
    return p;
}
float4 ps(P p) : SV_Target {
    // which point of the window lies here: how far from the left to the right side of this very height (worked out here, not
    // between the net's corners: those would leave small teeth on everything that leans)
    float2 uv = float2((p.at.x - p.side.x) / max(p.side.y - p.side.x, 0.01), p.side.z);
    // how far outside the window's own edge (its corners round) this point is, in points of the screen
    float2 q = abs(uv - 0.5) * size - (size * 0.5 - round_);
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - round_;
    float2 g = float2(ddx(d), ddy(d));
    float a = saturate(0.5 - d / max(length(g), 1e-4)) * fade;
    return float4(pic.Sample(how, uv).rgb * a, a);
}
";

/// The compiled programs (None when this PC cannot compile them). Worked out once, on a thread of its own (see `prepare`).
fn code() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    static CODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
    CODE.get_or_init(|| {
        let make = |main: &std::ffi::CStr, kind: &std::ffi::CStr| unsafe {
            let (mut out, mut errs): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
            let r = D3DCompile(
                HLSL.as_ptr() as *const _,
                HLSL.len(),
                PCSTR(c"pour".as_ptr() as *const u8),
                None,
                None,
                PCSTR(main.as_ptr() as *const u8),
                PCSTR(kind.as_ptr() as *const u8),
                1 << 15,
                0,
                &mut out,
                Some(&mut errs),
            );
            if let Err(e) = r {
                crate::log!("genie: its shader could not be compiled ({e}): slices are used");
                return None;
            }
            let b = out?;
            Some(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
        };
        Some((make(c"vs", c"vs_4_0")?, make(c"ps", c"ps_4_0")?))
    })
    .as_ref()
}

/// Gets the programs ready before they are needed.
pub fn prepare() {
    let _ = std::thread::Builder::new().name("genie-shader".into()).spawn(|| {
        let _ = code();
    });
}

/// A window's picture on the graphics card, with smaller and smaller copies of itself for where it is squeezed.
pub struct Pic {
    view: ID3D11ShaderResourceView,
    size: (f32, f32),
}

impl Pic {
    /// From rows of blue, green, red and one unused byte.
    pub fn new(dev: &ID3D11Device, px: &[u8], w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
            return None;
        }
        Self::made(dev, w, h, |ctx, tex| unsafe {
            ctx.UpdateSubresource(tex, 0, None, px.as_ptr() as *const _, w * 4, 0);
            Some(())
        })
    }

    /// p618: from a picture another device of this app has on the graphics card (its shared handle): nothing goes through the
    /// processor.
    pub fn open(dev: &ID3D11Device, share: windows::Win32::Foundation::HANDLE, w: u32, h: u32) -> Option<Self> {
        let mut from: Option<ID3D11Texture2D> = None;
        unsafe { dev.OpenSharedResource(share, &mut from) }
            .map_err(|e| crate::log!("genie: the window's picture could not be handed over: {e}"))
            .ok()?;
        let from = from?;
        Self::made(dev, w, h, |ctx, tex| unsafe {
            ctx.CopySubresourceRegion(tex, 0, 0, 0, 0, &from, 0, None);
            Some(())
        })
    }

    fn made(
        dev: &ID3D11Device,
        w: u32,
        h: u32,
        fill: impl FnOnce(&ID3D11DeviceContext, &ID3D11Texture2D) -> Option<()>,
    ) -> Option<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 0,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
        };
        unsafe {
            let ctx = dev.GetImmediateContext().ok()?;
            let mut tex = None;
            dev.CreateTexture2D(&desc, None, Some(&mut tex)).ok()?;
            let tex = tex?;
            fill(&ctx, &tex)?;
            let mut view = None;
            dev.CreateShaderResourceView(&tex, None, Some(&mut view)).ok()?;
            let view = view?;
            ctx.GenerateMips(&view);
            Some(Self { view, size: (w as f32, h as f32) })
        }
    }
}

/// What the program is told for a picture.
#[repr(C)]
struct Say {
    view: [f32; 2],
    fade: f32,
    round: f32,
    size: [f32; 2],
    spare: [f32; 2],
}

/// One picture to draw: how it lies, and how round the window's corners are (pixels).
pub struct Job<'a> {
    pub pic: &'a Pic,
    pub shape: Shape,
    pub round: f32,
}

/// Draws the pictures.
pub struct Pourer {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    net: ID3D11Buffer,
    say: ID3D11Buffer,
    how: ID3D11SamplerState,
    over: ID3D11BlendState,
    flat: ID3D11RasterizerState,
}

impl Pourer {
    pub fn new(dev: &ID3D11Device) -> Option<Self> {
        let (vcode, pcode) = code()?;
        unsafe {
            let (mut vs, mut ps, mut layout, mut net, mut say) = (None, None, None, None, None);
            let (mut how, mut over, mut flat) = (None, None, None);
            dev.CreateVertexShader(vcode, None, Some(&mut vs)).ok()?;
            dev.CreatePixelShader(pcode, None, Some(&mut ps)).ok()?;
            let item = |name: &'static std::ffi::CStr, kind: DXGI_FORMAT, at: u32| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr() as *const u8),
                Format: kind,
                AlignedByteOffset: at,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                ..Default::default()
            };
            let items =
                [item(c"POSITION", DXGI_FORMAT_R32G32_FLOAT, 0), item(c"TEXCOORD", DXGI_FORMAT_R32G32B32_FLOAT, 8)];
            dev.CreateInputLayout(&items, vcode, Some(&mut layout)).ok()?;
            let buffer = |bytes: usize, kind: D3D11_BIND_FLAG| D3D11_BUFFER_DESC {
                ByteWidth: bytes as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: kind.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            dev.CreateBuffer(&buffer(POINTS * size_of::<Point>(), D3D11_BIND_VERTEX_BUFFER), None, Some(&mut net))
                .ok()?;
            dev.CreateBuffer(&buffer(size_of::<Say>(), D3D11_BIND_CONSTANT_BUFFER), None, Some(&mut say)).ok()?;
            let s = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_ANISOTROPIC,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxAnisotropy: 16,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            dev.CreateSamplerState(&s, Some(&mut how)).ok()?;
            let mut b = D3D11_BLEND_DESC::default();
            b.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            dev.CreateBlendState(&b, Some(&mut over)).ok()?;
            let r = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            dev.CreateRasterizerState(&r, Some(&mut flat)).ok()?;
            Some(Self {
                dev: dev.clone(),
                ctx: dev.GetImmediateContext().ok()?,
                vs: vs?,
                ps: ps?,
                layout: layout?,
                net: net?,
                say: say?,
                how: how?,
                over: over?,
                flat: flat?,
            })
        }
    }

    fn put<T>(&self, buf: &ID3D11Buffer, what: &[T]) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            std::ptr::copy_nonoverlapping(what.as_ptr(), m.pData as *mut T, what.len());
            self.ctx.Unmap(buf, 0);
        }
        Ok(())
    }

    /// Draws the pictures (the first lies lowest) into `onto`, `w` x `h` pixels, whose corner is at `origin`.
    pub fn draw(&self, onto: &ID3D11Texture2D, w: u32, h: u32, origin: (f32, f32), jobs: &[Job]) -> Result<()> {
        let c = &self.ctx;
        unsafe {
            let mut rt = None;
            self.dev.CreateRenderTargetView(onto, None, Some(&mut rt))?;
            let Some(rt) = rt else { return Ok(()) };
            c.ClearRenderTargetView(&rt, &[0.0; 4]);
            c.OMSetRenderTargets(Some(&[Some(rt)]), None);
            c.OMSetBlendState(&self.over, None, u32::MAX);
            c.RSSetState(&self.flat);
            let view = D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() };
            c.RSSetViewports(Some(&[view]));
            c.IASetInputLayout(&self.layout);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            let (stride, zero) = (size_of::<Point>() as u32, 0u32);
            c.IASetVertexBuffers(0, 1, Some(&Some(self.net.clone())), Some(&stride), Some(&zero));
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(&self.ps, None);
            c.GSSetShader(None, None);
            c.VSSetConstantBuffers(0, Some(&[Some(self.say.clone())]));
            c.PSSetConstantBuffers(0, Some(&[Some(self.say.clone())]));
            c.PSSetSamplers(0, Some(&[Some(self.how.clone())]));
            for j in jobs {
                let say = Say {
                    view: [2.0 / w.max(1) as f32, 2.0 / h.max(1) as f32],
                    fade: j.shape.fade,
                    round: j.round,
                    size: [j.pic.size.0, j.pic.size.1],
                    spare: [0.0; 2],
                };
                self.put(&self.say, &[say])?;
                self.put(&self.net, &net(&j.shape, origin))?;
                c.PSSetShaderResources(0, Some(&[Some(j.pic.view.clone())]));
                c.Draw(POINTS as u32, 0);
            }
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
        }
        Ok(())
    }
}

/// A corner of the net: where it is (x, y), the window's left and right side at that height, and which part of the window lies
/// there (0 its top, 1 its bottom).
type Point = [f32; 5];

/// The net for a shape: for each row's edge its left and right corner. It reaches a little past the window on all sides, for
/// the soft edge.
fn net(s: &Shape, origin: (f32, f32)) -> Vec<Point> {
    const PAST: f32 = 1.5;
    let tall = (s.bottom - s.top).max(0.01);
    let mut v = Vec::with_capacity(POINTS);
    for i in 0..=ROWS {
        let y = lerp(s.top - PAST, s.bottom + PAST, i as f32 / ROWS as f32);
        let (l, r) = s.sides(y);
        let (l, r) = (l - origin.0, r - origin.0);
        for x in [l - PAST, r + PAST] {
            v.push([x, y - origin.1, l, r, (y - s.top) / tall]);
        }
    }
    v
}

/// A window's picture made small to be kept (a JPEG, in memory only), and back (its rows, its width and height).
pub fn pack(px: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STREAM_SEEK_SET};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let bmp = wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGR, w * 4, px).ok()?;
        let to = windows::Win32::UI::Shell::SHCreateMemStream(None)?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()).ok()?;
        enc.Initialize(&to, WICBitmapEncoderNoCache).ok()?;
        let (mut fr, mut opts): (Option<IWICBitmapFrameEncode>, Option<IPropertyBag2>) = (None, None);
        enc.CreateNewFrame(&mut fr, &mut opts).ok()?;
        let fr = fr?;
        fr.Initialize(opts.as_ref()).ok()?;
        fr.SetSize(w, h).ok()?;
        let mut kind = GUID_WICPixelFormat24bppBGR;
        fr.SetPixelFormat(&mut kind).ok()?;
        let plain = WICConvertBitmapSource(&kind, &bmp).ok()?;
        fr.WriteSource(&plain, std::ptr::null()).ok()?;
        fr.Commit().ok()?;
        enc.Commit().ok()?;
        let mut st = Default::default();
        to.Stat(&mut st, STATFLAG_NONAME).ok()?;
        let mut out = vec![0u8; usize::try_from(st.cbSize).ok()?];
        to.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut got = 0u32;
        to.Read(out.as_mut_ptr() as *mut _, out.len() as u32, Some(&mut got)).ok().ok()?;
        out.truncate(got as usize);
        (!out.is_empty()).then_some(out)
    }
}

pub fn unpack(jpg: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let from = wic.CreateStream().ok()?;
        from.InitializeFromMemory(jpg).ok()?;
        let dec = wic.CreateDecoderFromStream(&from, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let pic = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGR, &dec.GetFrame(0).ok()?).ok()?;
        let (mut w, mut h) = (0, 0);
        pic.GetSize(&mut w, &mut h).ok()?;
        let mut px = vec![0u8; w as usize * h as usize * 4];
        pic.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        Some((px, w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAY: Way = Way { from: (120.0, 80.0, 1200.0, 760.0), to: (900.0, 1040.0, 56.0) };

    #[test]
    fn begins_as_the_window_and_ends_in_the_icon() {
        let s = WAY.at(0.0);
        assert_eq!((s.top, s.bottom, s.fade), (80.0, 840.0, 1.0));
        for y in [80.0, 400.0, 840.0] {
            assert_eq!(s.sides(y), (120.0, 1320.0));
        }
        let s = WAY.at(1.0);
        assert!(s.top > 1010.0 && s.bottom < 1070.0 && s.top < s.bottom && s.fade == 0.0);
        let (l, r) = s.sides(s.top);
        assert!(l > 870.0 && r < 930.0 && l < r);
    }

    #[test]
    fn never_goes_too_far_or_back() {
        for way in [
            WAY,
            Way { to: (300.0, 860.0, 48.0), ..WAY },
            Way { to: (60.0, 200.0, 48.0), ..WAY },
            Way { from: (0.0, 0.0, 1920.0, 1080.0), to: (960.0, 1040.0, 60.0) },
        ] {
            let mut last = way.at(0.0);
            for i in 1..=120 {
                let s = way.at(i as f32 / 120.0);
                assert!(s.top >= last.top.min(way.to.1 - 30.0) - 0.01 && s.top <= s.bottom, "{way:?} {i}");
                let toward = |a: f32, b: f32, to: f32| (b - to).abs() <= (a - to).abs() + 0.01;
                assert!(toward(last.bottom, s.bottom, way.to.1 + 0.30 * way.to.2), "{way:?} {i}");
                // (no jump from one moment to the next: a twentieth of the way at most)
                assert!((s.top - last.top).abs() < 40.0 && (s.bottom - last.bottom).abs() < 60.0, "{way:?} {i}");
                for k in 0..=10 {
                    let (l, r) = s.sides(s.height(k as f32 / 10.0));
                    assert!(l < r && r - l <= way.from.2 + 0.01);
                }
                last = s;
            }
        }
    }

    #[test]
    fn a_picture_is_kept_and_comes_back() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let (w, h) = (64u32, 40u32);
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 3) as u8, (i / w * 5) as u8, 90, 0]).collect();
        let jpg = pack(&px, w, h).unwrap();
        assert!(jpg.len() < px.len() / 2);
        let (back, bw, bh) = unpack(&jpg).unwrap();
        assert_eq!((bw, bh), (w, h));
        let far = px.iter().zip(&back).enumerate().filter(|(i, _)| i % 4 != 3);
        assert!(far.map(|(_, (a, b))| a.abs_diff(*b)).max().unwrap() < 14);
    }
}
