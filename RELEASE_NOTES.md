## Novidades da versão v0.2.0

### Desempenho & Arquitetura 100% na GPU (`sxc-capture` / `sxc-codec` / `sxc-session`)
- **Pipeline GPU Zero-Readback:** a captura de monitor (DXGI Desktop Duplication) e de janela (Windows Graphics Capture) agora permanece direto na VRAM da placa de vídeo sem copiar frames para a RAM (`Map`/`Unmap`), passando texturas `ID3D11Texture2D` convertidas para `NV12` diretamente para o encoder via `MFCreateDXGISurfaceBuffer`.
- **Escala e conversão BGRA → NV12 por hardware:** `ID3D11VideoProcessor` realiza o redimensionamento com preservação de proporção (letterbox) e conversão de cores direto na GPU.
- **Tone-mapping HDR → SDR na GPU (HLSL):** telas HDR e RTX HDR (`RGBA16F` scRGB e `R10G10B10A2` PQ10) são convertidas para SDR em shader HLSL dedicado direto na placa de vídeo com curva soft-knee suave.
- **Simulcast Eco 720p na GPU:** quando um espectador entra ou alterna para o modo econômico, a camada secundária também é escalada e codificada na GPU reaproveitando o mesmo dispositivo D3D11 e a textura SDR já convertida (custo praticamente zero de CPU).
- **Fallback automático preservado:** encoders por software e fallback GDI (`PrintWindow`) continuam funcionando automaticamente quando necessário.
