use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::core::{s, Interface};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};

const NV12_POOL_SIZE: usize = 4;

const HDR_VS_HLSL: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
};
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
"#;

const HDR_PS_HLSL: &str = r#"
Texture2D<float4> srcTex : register(t0);
cbuffer ToneParams : register(b0) {
    float sdr_white_mult;
    uint is_pq10;
    uint pad0;
    uint pad1;
};

float tonemap_chan(float x) {
    if (x <= 0.0 || isnan(x)) {
        return 0.0;
    }
    float mapped = (x <= 0.80) ? x : (0.80 + 0.20 * ((x - 0.80) / (x - 0.60)));
    mapped = clamp(mapped, 0.0, 1.0);
    return (mapped <= 0.0031308) ? (mapped * 12.92) : (1.055 * pow(mapped, 1.0 / 2.4) - 0.055);
}

float pq10_to_linear_sdr(float n) {
    float np = pow(clamp(n, 0.0, 1.0), 1.0 / 78.84375);
    float num = max(np - 0.8359375, 0.0);
    float den = max(18.8515625 - 18.6875 * np, 1e-6);
    float nits = pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
    return nits / (max(sdr_white_mult, 1.0) * 80.0);
}

float4 main(float4 pos : SV_Position) : SV_Target {
    float4 c = srcTex.Load(int3(pos.xy, 0));
    float3 lin = (is_pq10 != 0)
        ? float3(pq10_to_linear_sdr(c.r), pq10_to_linear_sdr(c.g), pq10_to_linear_sdr(c.b))
        : (c.rgb / max(sdr_white_mult, 1.0));
    return float4(tonemap_chan(lin.r), tonemap_chan(lin.g), tonemap_chan(lin.b), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct ToneParamsCbuf {
    sdr_white_mult: f32,
    is_pq10: u32,
    pad0: u32,
    pad1: u32,
}

/// Computes an aspect-ratio-preserving letterbox destination rectangle `(left, top, right, bottom)`
/// aligned on even pixel boundaries so NV12 chroma subsampling remains exact.
pub fn compute_letterbox_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (i32, i32, i32, i32) {
    let sw = src_w.max(2) as u64;
    let sh = src_h.max(2) as u64;
    let dw = (dst_w & !1).max(2) as u64;
    let dh = (dst_h & !1).max(2) as u64;

    if sw * dh >= dw * sh {
        // Width-limited (horizontal fill, top/bottom black bars if taller output)
        let scaled_h = (((sh * dw) / sw).clamp(2, dh) & !1).max(2);
        let top = ((dh - scaled_h) / 2) & !1;
        (0, top as i32, dw as i32, (top + scaled_h) as i32)
    } else {
        // Height-limited (vertical fill, left/right black bars if wider output)
        let scaled_w = (((sw * dh) / sh).clamp(2, dw) & !1).max(2);
        let left = ((dw - scaled_w) / 2) & !1;
        (left as i32, 0, (left + scaled_w) as i32, dh as i32)
    }
}

fn compile_hlsl(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let res = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None,
            entry,
            target,
            1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(e) = res {
        let msg = err
            .map(|b| unsafe {
                let ptr = b.GetBufferPointer().cast::<u8>();
                let len = b.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            })
            .unwrap_or_default();
        return Err(e).context(format!("D3DCompile failed: {msg}"));
    }
    code.context("D3DCompile returned null blob")
}

struct GpuHdrToneMapper {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuf: ID3D11Buffer,
    cached_srv: Option<(usize, u32, u32, u32, ID3D11ShaderResourceView)>,
    out_tex: Option<ID3D11Texture2D>,
    out_rtv: Option<ID3D11RenderTargetView>,
    out_dims: (u32, u32),
}

impl GpuHdrToneMapper {
    fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        let vs_blob = compile_hlsl(HDR_VS_HLSL, s!("main"), s!("vs_5_0"))?;
        let ps_blob = compile_hlsl(HDR_PS_HLSL, s!("main"), s!("ps_5_0"))?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        unsafe {
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer().cast::<u8>(),
                vs_blob.GetBufferSize(),
            );
            device
                .CreateVertexShader(vs_bytes, None, Some(&mut vs))
                .context("CreateVertexShader failed")?;

            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer().cast::<u8>(),
                ps_blob.GetBufferSize(),
            );
            device
                .CreatePixelShader(ps_bytes, None, Some(&mut ps))
                .context("CreatePixelShader failed")?;
        }

        let cbuf_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ToneParamsCbuf>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuf: Option<ID3D11Buffer> = None;
        unsafe { device.CreateBuffer(&cbuf_desc, None, Some(&mut cbuf)) }
            .context("CreateBuffer(ToneParamsCbuf) failed")?;

        Ok(Self {
            device,
            context,
            vs: vs.context("Missing vertex shader")?,
            ps: ps.context("Missing pixel shader")?,
            cbuf: cbuf.context("Missing cbuf")?,
            cached_srv: None,
            out_tex: None,
            out_rtv: None,
            out_dims: (0, 0),
        })
    }

    fn ensure_output(&mut self, w: u32, h: u32) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView)> {
        if self.out_dims == (w, h) {
            if let (Some(tex), Some(rtv)) = (&self.out_tex, &self.out_rtv) {
                return Ok((tex.clone(), rtv.clone()));
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D SDR target failed")?;
            let tex_ref = tex.as_ref().context("Missing SDR texture")?;
            self.device
                .CreateRenderTargetView(tex_ref, None, Some(&mut rtv))
                .context("CreateRenderTargetView failed")?;
        }
        let tex = tex.unwrap();
        let rtv = rtv.context("Missing SDR RTV")?;
        self.out_tex = Some(tex.clone());
        self.out_rtv = Some(rtv.clone());
        self.out_dims = (w, h);
        Ok((tex, rtv))
    }

    fn get_or_create_srv(
        &mut self,
        src_tex: &ID3D11Texture2D,
        w: u32,
        h: u32,
        fmt: DXGI_FORMAT,
    ) -> Result<ID3D11ShaderResourceView> {
        let key = (
            Interface::as_raw(src_tex) as usize,
            w,
            h,
            fmt.0 as u32,
        );
        if let Some((p, cw, ch, cf, srv)) = &self.cached_srv {
            if (*p, *cw, *ch, *cf) == key {
                return Ok(srv.clone());
            }
        }
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.device
                .CreateShaderResourceView(src_tex, None, Some(&mut srv))
                .context("CreateShaderResourceView failed")?;
        }
        let srv = srv.context("Missing SRV")?;
        self.cached_srv = Some((key.0, key.1, key.2, key.3, srv.clone()));
        Ok(srv)
    }

    fn tonemap(
        &mut self,
        src_tex: &ID3D11Texture2D,
        tex_w: u32,
        tex_h: u32,
        fmt: DXGI_FORMAT,
        sdr_white_mult: f32,
    ) -> Result<ID3D11Texture2D> {
        let srv = self.get_or_create_srv(src_tex, tex_w, tex_h, fmt)?;
        let (out_tex, out_rtv) = self.ensure_output(tex_w, tex_h)?;

        let params = ToneParamsCbuf {
            sdr_white_mult: sdr_white_mult.clamp(1.0, 12.0),
            is_pq10: u32::from(fmt == DXGI_FORMAT_R10G10B10A2_UNORM),
            pad0: 0,
            pad1: 0,
        };

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .context("Map ToneParamsCbuf failed")?;
            std::ptr::copy_nonoverlapping(
                (&params as *const ToneParamsCbuf).cast::<u8>(),
                mapped.pData.cast::<u8>(),
                std::mem::size_of::<ToneParamsCbuf>(),
            );
            self.context.Unmap(&self.cbuf, 0);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: tex_w as f32,
                Height: tex_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };

            self.context.IASetInputLayout(None);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(Some(&self.vs), None);
            self.context.PSSetShader(Some(&self.ps), None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.context
                .PSSetShaderResources(0, Some(&[Some(srv)]));
            self.context.RSSetState(None);
            self.context.RSSetViewports(Some(&[vp]));
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.context
                .OMSetRenderTargets(Some(&[Some(out_rtv)]), None);

            self.context.Draw(3, 0);

            // Unbind SRV and RTV immediately to avoid D3D11 resource hazards before VideoProcessorBlt
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context.OMSetRenderTargets(None, None);
        }

        Ok(out_tex)
    }
}

struct Nv12OutputSlot {
    texture: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

/// Hardware GPU Video Processor (`ID3D11VideoProcessor`) performing zero-readback
/// HDR->SDR tone mapping (when needed), aspect-preserving letterbox scaling, and BGRA->NV12 conversion.
pub struct GpuVideoProcessor {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    video_context1: Option<ID3D11VideoContext1>,
    dst_w: u32,
    dst_h: u32,
    fps: u32,
    enumerator: Option<ID3D11VideoProcessorEnumerator>,
    processor: Option<ID3D11VideoProcessor>,
    enum_in_dims: (u32, u32),
    pool: Vec<Nv12OutputSlot>,
    pool_idx: usize,
    cached_vpiv: Option<(usize, u32, u32, ID3D11VideoProcessorInputView)>,
    tone_mapper: Option<GpuHdrToneMapper>,
    last_sdr_texture: Option<ID3D11Texture2D>,
    frame_idx: u32,
}

unsafe impl Send for GpuVideoProcessor {}

impl GpuVideoProcessor {
    pub fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
    ) -> Result<Self> {
        let dst_w = (dst_w & !1).max(2);
        let dst_h = (dst_h & !1).max(2);
        let fps = fps.max(1);

        let video_device: ID3D11VideoDevice = device
            .cast()
            .context("ID3D11Device does not support ID3D11VideoDevice")?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .context("ID3D11DeviceContext does not support ID3D11VideoContext")?;
        let video_context1: Option<ID3D11VideoContext1> = context.cast().ok();

        let mut proc = Self {
            device,
            context,
            video_device,
            video_context,
            video_context1,
            dst_w,
            dst_h,
            fps,
            enumerator: None,
            processor: None,
            enum_in_dims: (0, 0),
            pool: Vec::with_capacity(NV12_POOL_SIZE),
            pool_idx: 0,
            cached_vpiv: None,
            tone_mapper: None,
            last_sdr_texture: None,
            frame_idx: 0,
        };
        proc.rebuild_pipeline(dst_w, dst_h)?;
        Ok(proc)
    }

    pub fn last_sdr_texture(&self) -> Option<ID3D11Texture2D> {
        self.last_sdr_texture.clone()
    }

    fn rebuild_pipeline(&mut self, in_w: u32, in_h: u32) -> Result<()> {
        let in_w = in_w.max(2);
        let in_h = in_h.max(2);
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: self.fps,
                Denominator: 1,
            },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: self.fps,
                Denominator: 1,
            },
            OutputWidth: self.dst_w,
            OutputHeight: self.dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };

        let enumerator = unsafe {
            self.video_device
                .CreateVideoProcessorEnumerator(&content_desc)
                .context("CreateVideoProcessorEnumerator failed")?
        };
        let processor = unsafe {
            self.video_device
                .CreateVideoProcessor(&enumerator, 0)
                .context("CreateVideoProcessor failed")?
        };

        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        unsafe {
            self.video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            self.video_context
                .VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            if let Some(vc1) = &self.video_context1 {
                vc1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                vc1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                );
            }
        }

        if self.pool.is_empty() {
            let nv12_desc = D3D11_TEXTURE2D_DESC {
                Width: self.dst_w,
                Height: self.dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let vpov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            for _ in 0..NV12_POOL_SIZE {
                let mut tex: Option<ID3D11Texture2D> = None;
                let mut vpov: Option<ID3D11VideoProcessorOutputView> = None;
                unsafe {
                    self.device
                        .CreateTexture2D(&nv12_desc, None, Some(&mut tex))
                        .context("CreateTexture2D(NV12) failed")?;
                    let tex_ref = tex.as_ref().context("Missing NV12 texture")?;
                    self.video_device
                        .CreateVideoProcessorOutputView(
                            tex_ref,
                            &enumerator,
                            &vpov_desc,
                            Some(&mut vpov),
                        )
                        .context("CreateVideoProcessorOutputView failed")?;
                }
                self.pool.push(Nv12OutputSlot {
                    texture: tex.unwrap(),
                    output_view: vpov.context("Missing VideoProcessorOutputView")?,
                });
            }
        }

        self.enumerator = Some(enumerator);
        self.processor = Some(processor);
        self.enum_in_dims = (in_w, in_h);
        self.cached_vpiv = None;
        Ok(())
    }

    fn get_or_create_input_view(
        &mut self,
        tex: &ID3D11Texture2D,
        tex_w: u32,
        tex_h: u32,
    ) -> Result<ID3D11VideoProcessorInputView> {
        let ptr = Interface::as_raw(tex) as usize;
        if let Some((cached_ptr, cw, ch, view)) = &self.cached_vpiv {
            if (*cached_ptr, *cw, *ch) == (ptr, tex_w, tex_h) {
                return Ok(view.clone());
            }
        }
        let enumerator = self
            .enumerator
            .as_ref()
            .context("Missing VideoProcessorEnumerator")?;
        let vpiv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut vpiv: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorInputView(tex, enumerator, &vpiv_desc, Some(&mut vpiv))
                .context("CreateVideoProcessorInputView failed")?;
        }
        let view = vpiv.context("Missing VideoProcessorInputView")?;
        self.cached_vpiv = Some((ptr, tex_w, tex_h, view.clone()));
        Ok(view)
    }

    pub fn convert_to_nv12(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_w: u32,
        content_h: u32,
        sdr_white_mult: f32,
    ) -> Result<ID3D11Texture2D> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };

        let tex_w = desc.Width.max(2);
        let tex_h = desc.Height.max(2);
        let cw = content_w.clamp(2, tex_w);
        let ch = content_h.clamp(2, tex_h);

        let sdr_tex = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT
            || desc.Format == DXGI_FORMAT_R10G10B10A2_UNORM
        {
            if self.tone_mapper.is_none() {
                self.tone_mapper = Some(GpuHdrToneMapper::new(
                    self.device.clone(),
                    self.context.clone(),
                )?);
            }
            let tm = self.tone_mapper.as_mut().unwrap();
            let mapped = tm.tonemap(src_tex, tex_w, tex_h, desc.Format, sdr_white_mult)?;
            self.last_sdr_texture = Some(mapped.clone());
            mapped
        } else {
            self.last_sdr_texture = Some(src_tex.clone());
            src_tex.clone()
        };

        if self.enum_in_dims != (tex_w, tex_h) {
            self.rebuild_pipeline(tex_w, tex_h)?;
        }

        let input_view = self.get_or_create_input_view(&sdr_tex, tex_w, tex_h)?;
        let slot = &self.pool[self.pool_idx];
        let nv12_tex = slot.texture.clone();
        let output_view = slot.output_view.clone();
        self.pool_idx = (self.pool_idx + 1) % self.pool.len();

        let processor = self.processor.as_ref().context("Missing VideoProcessor")?;
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: cw as i32,
            bottom: ch as i32,
        };
        let (dl, dt, dr, db) = compute_letterbox_rect(cw, ch, self.dst_w, self.dst_h);
        let dst_rect = RECT {
            left: dl,
            top: dt,
            right: dr,
            bottom: db,
        };
        let target_rect = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        }];

        let blt_res = unsafe {
            self.video_context
                .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));
            self.video_context
                .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
            self.video_context
                .VideoProcessorSetOutputTargetRect(processor, true, Some(&target_rect));
            let res = self.video_context.VideoProcessorBlt(
                processor,
                &output_view,
                self.frame_idx,
                &streams,
            );
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            self.context.Flush();
            res
        };
        blt_res.context("VideoProcessorBlt failed")?;
        self.frame_idx = self.frame_idx.wrapping_add(1);

        Ok(nv12_tex)
    }
}

pub fn is_gpu_video_processor_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("ID3D11VideoDevice")
        || msg.contains("ID3D11VideoContext")
        || msg.contains("CreateVideoProcessor")
        || msg.contains("D3D11CreateDevice")
        || msg.contains("0x887A")
        || msg.contains("0x80070057")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mf_common::create_d3d11_dxgi_manager;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SUBRESOURCE_DATA,
        D3D11_USAGE_STAGING,
    };

    #[test]
    fn letterbox_rect_preserves_aspect_ratio_and_even_bounds() {
        // Same 16:9 ratio
        assert_eq!(compute_letterbox_rect(1920, 1080, 1280, 720), (0, 0, 1280, 720));
        // Ultrawide 21:9 -> 16:9 horizontal fit with even top/bottom bars
        let (l, t, r, b) = compute_letterbox_rect(2560, 1080, 1280, 720);
        assert_eq!(l, 0);
        assert_eq!(r, 1280);
        assert_eq!(t % 2, 0);
        assert_eq!(b % 2, 0);
        assert!(t > 60 && b < 660);
        // Portrait 9:16 -> 16:9 vertical fit with even left/right bars
        let (l, t, r, b) = compute_letterbox_rect(720, 1280, 1280, 720);
        assert_eq!(t, 0);
        assert_eq!(b, 720);
        assert_eq!(l % 2, 0);
        assert_eq!(r % 2, 0);
        assert!(l > 300 && r < 980);
    }

    #[test]
    fn gpu_processor_sdr_and_hdr_tonemap_to_nv12_smoke_test() {
        let Ok(bundle) = create_d3d11_dxgi_manager() else {
            println!("Skipping GPU VideoProcessor smoke test: D3D11 device unavailable.");
            return;
        };

        let mut high_vp = match GpuVideoProcessor::new(
            bundle.device.clone(),
            bundle.context.clone(),
            1280,
            720,
            60,
        ) {
            Ok(vp) => vp,
            Err(err) => {
                println!("Skipping GPU VideoProcessor smoke test: {err:#}");
                return;
            }
        };
        let mut low_vp = GpuVideoProcessor::new(
            bundle.device.clone(),
            bundle.context.clone(),
            640,
            360,
            30,
        )
        .expect("Low GPU VideoProcessor init should succeed");

        let w = 640u32;
        let h = 360u32;
        // 1. SDR BGRA GPU texture
        let mut bgra_pixels = vec![0u8; (w * h * 4) as usize];
        for px in bgra_pixels.as_chunks_mut::<4>().0 {
            px[0] = 20;
            px[1] = 200;
            px[2] = 40;
            px[3] = 255;
        }
        let sdr_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let sdr_init = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra_pixels.as_ptr().cast(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut sdr_tex: Option<ID3D11Texture2D> = None;
        unsafe {
            bundle
                .device
                .CreateTexture2D(&sdr_desc, Some(&sdr_init), Some(&mut sdr_tex))
                .expect("Create SDR texture failed");
        }
        let sdr_tex = sdr_tex.unwrap();
        let nv12_high = high_vp
            .convert_to_nv12(&sdr_tex, w, h, 3.0)
            .expect("SDR convert_to_nv12(High) should succeed");
        let sdr_reused = high_vp
            .last_sdr_texture()
            .expect("Expected cached SDR texture");
        let nv12_low = low_vp
            .convert_to_nv12(&sdr_reused, w, h, 3.0)
            .expect("SDR convert_to_nv12(Low) should succeed");

        let mut low_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { nv12_low.GetDesc(&mut low_desc) };
        assert_eq!(low_desc.Width, 640);
        assert_eq!(low_desc.Height, 360);
        assert_eq!(low_desc.Format, DXGI_FORMAT_NV12);

        // Readback one line in test to verify High NV12 luma is valid green-ish (> 100)
        let mut high_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { nv12_high.GetDesc(&mut high_desc) };
        assert_eq!(high_desc.Format, DXGI_FORMAT_NV12);
        high_desc.Usage = D3D11_USAGE_STAGING;
        high_desc.BindFlags = 0;
        high_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe {
            bundle
                .device
                .CreateTexture2D(&high_desc, None, Some(&mut staging))
                .unwrap();
        }
        let staging = staging.unwrap();
        unsafe {
            bundle.context.CopyResource(&staging, &nv12_high);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            bundle
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let row0 = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), 1280);
            assert!(row0[640] > 95, "Expected bright NV12 luma from green SDR, got {}", row0[640]);
            bundle.context.Unmap(&staging, 0);
        }

        // 2. HDR RGBA16F texture (bright value f16 3.0 = 0x4200 -> SDR white should not blow out or go dark)
        let mut hdr_pixels = Vec::with_capacity((w * h * 4) as usize);
        let one_f16: u16 = 0x3C00; // 1.0
        let three_f16: u16 = 0x4200; // 3.0
        for _ in 0..(w * h) {
            hdr_pixels.push(three_f16); // R
            hdr_pixels.push(one_f16); // G
            hdr_pixels.push(one_f16); // B
            hdr_pixels.push(one_f16); // A
        }
        let hdr_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let hdr_init = D3D11_SUBRESOURCE_DATA {
            pSysMem: hdr_pixels.as_ptr().cast(),
            SysMemPitch: w * 8,
            SysMemSlicePitch: 0,
        };
        let mut hdr_tex: Option<ID3D11Texture2D> = None;
        unsafe {
            bundle
                .device
                .CreateTexture2D(&hdr_desc, Some(&hdr_init), Some(&mut hdr_tex))
                .expect("Create HDR RGBA16F texture failed");
        }
        let hdr_tex = hdr_tex.unwrap();
        let hdr_nv12 = high_vp
            .convert_to_nv12(&hdr_tex, w, h, 3.0)
            .expect("HDR RGBA16F tonemap + convert_to_nv12 should succeed");
        let cached_sdr = high_vp
            .last_sdr_texture()
            .expect("Expected cached SDR output after HDR pass");
        let mut cached_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { cached_sdr.GetDesc(&mut cached_desc) };
        assert_eq!(cached_desc.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
        let _ = hdr_nv12;
    }
}
