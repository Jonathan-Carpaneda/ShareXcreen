<div align="center">

<img src="assets/logo.svg" alt="ShareXcreen Logo" width="96" height="96" />

# ShareXcreen

**Compartilhamento de tela nativo em Rust para Windows, com rede mesh P2P integrada (QUIC), pipeline 100% GPU Zero-Readback (NVENC / AMF / QSV), tone-mapping HDR → SDR e áudio por aplicativo com anti-eco do Discord.**

[![Release](https://img.shields.io/github/v/release/Jonathan-Carpaneda/ShareXcreen?style=flat-square&color=22C55E&label=release)](https://github.com/Jonathan-Carpaneda/ShareXcreen/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Jonathan-Carpaneda/ShareXcreen/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Jonathan-Carpaneda/ShareXcreen/actions)
[![Rust](https://img.shields.io/badge/Rust-2021-18181B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-18181B?style=flat-square)](https://github.com/Jonathan-Carpaneda/ShareXcreen/releases)
[![Licença](https://img.shields.io/badge/Licen%C3%A7a-MIT-18181B?style=flat-square)](https://github.com/Jonathan-Carpaneda/ShareXcreen/blob/main/LICENSE)

[Instalação](#-instalação-atualização--desinstalação) · [Recursos](#-recursos-principais) · [Como Funciona](#-como-funciona-pipeline--rede) · [Segurança](#-segurança-e-privacidade-para-você-e-seus-amigos) · [Arquitetura](#-arquitetura-do-workspace)

</div>

---

## ✨ Recursos Principais

### 🚀 Vídeo 100% GPU Zero-Readback
- **Captura direta na VRAM:** usa **DXGI Desktop Duplication** (monitores inteiros e jogos em tela cheia exclusiva) e **Windows Graphics Capture** (janelas isoladas sem sobreposição), mantendo o frame como `ID3D11Texture2D` na GPU sem copiar pixels para a RAM.
- **Encoders de Hardware + GPU Simulcast:** detecção automática de **NVIDIA NVENC**, **AMD AMF** e **Intel Quick Sync (QSV)** via Media Foundation (`MFCreateDXGISurfaceBuffer`), com fallback em software (OpenH264).
- **Simulcast em GPU (Eco 720p):** gera uma segunda camada de qualidade na mesma textura/dispositivo D3D11 para espectadores com internet instável, sem prejudicar quem está assistindo em qualidade máxima.
- **HDR & RTX HDR → SDR em Shader (HLSL):** detecta superfícies HDR (`RGBA16F` scRGB e `R10G10B10A2` PQ10) e aplica tone-mapping *soft-knee* direto na GPU para evitar brilho estourado na transmissão.
- **Frame Pacer de Alta Precisão:** temporizador de kernel `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` (~0,5 ms) travando **60 FPS** e taxas nativas (**120 / 144+ Hz**) com uso mínimo de CPU e redução automática de banda quando a tela está parada.

### 🖥️ Player Acelerado & Experiência Desktop Nativa
- **Renderização NV12 em Shader OpenGL (`glow`):** o decodificador entrega planos `NV12` (`Y` + `UV`) diretamente a um fragment shader GLSL (`#version 330 core` BT.601), eliminando conversão `NV12 → RGBA` na CPU e reduzindo em **~62%** o tráfego de upload de textura (com fallback RGBA automático).
- **Áudio por Aplicativo & Anti-Eco do Discord:** captura WASAPI *Desktop Loopback* ou *Process Loopback* vinculada automaticamente à janela transmitida, excluindo toda a árvore de processos do **Discord** para que seus amigos nunca ouçam a própria voz em eco.
- **Controle de Áudio Inteligente:** toda live inicia no mudo por padrão para o espectador, com controle de volume e porcentagem editável (`0%–200%`).
- **Abas Multi-Live com Reconexão Automática:** assista múltiplos amigos em abas estilo navegador no topo do app, com avatar, botão `×` e indicador de status (**verde** ao vivo, **amarelo** conectando/aguardando, **cinza** offline). Se o host encerrar e reabrir a live, o espectador que manteve a aba aberta **reconecta automaticamente**.
- **Interface Minimalista & Utilitária:** HUD flutuante, botão **Keyframe**, tela cheia real (`F11` / `Esc`), gráficos de telemetria (FPS / Bitrate / Latência), alternância suave entre tema **Escuro (Lua)** e **Claro (Sol)**, **instância única** (abrir o app foca/restaura a janela ativa) e **bandeja do Windows** nativa configurável na aba *Hardware*.

---

## 📦 Instalação, Atualização & Desinstalação

### Instalação Rápida (Windows 10 / 11)
1. Baixe o **`ShareXcreen-Setup.exe`** na página de [**Releases**](https://github.com/Jonathan-Carpaneda/ShareXcreen/releases).
2. Execute o instalador: ele clona o código oficial do GitHub, compila nativamente em modo `--release` na sua máquina e instala em `%LOCALAPPDATA%\ShareXcreen` com ícone oficial e atalhos opcionais na Área de Trabalho e Menu Iniciar.

> [!NOTE]
> Como o instalador compila nativamente a partir do código-fonte para garantir transparência total, ele requer **Git**, **Rust (`cargo`)** e ferramentas de build C++/Windows SDK instalados na máquina (o próprio Setup orienta caso algum pré-requisito esteja ausente).

### Atualização Integrada (`Updater.exe`)
- O ShareXcreen verifica automaticamente novas releases no GitHub (exibindo um banner discreto no topo e um painel dedicado em **Hardware → Versão & Atualizações**).
- Ao clicar em **Atualizar**, o **`Updater.exe`** encerra a instância ativa com segurança (inclusive quando minimizada na bandeja), baixa/compila a versão mais recente, substitui os binários (incluindo auto-atualização do próprio updater) e reabre o app pronto para uso.

### Desinstalação
- Utilize **`Uninstall-ShareXcreen.exe`** na pasta de instalação ou abra **Aplicativos Instalados** no Windows. É possível remover apenas os binários/atalhos mantendo conta e amigos salvos, ou apagar tudo por completo.

### Compilação Manual (Desenvolvedores)
```powershell
git clone https://github.com/Jonathan-Carpaneda/ShareXcreen.git
cd ShareXcreen
cargo test --workspace
cargo build --release --workspace
```

---

## ⚙️ Como Funciona (Pipeline & Rede)

```mermaid
flowchart LR
    Cap["Captura DXGI / WGC (VRAM)"] --> Proc["Shader HLSL HDR->SDR + ID3D11VideoProcessor (NV12)"]
    Proc --> Enc["NVENC / AMF / QSV + GPU Simulcast (Eco 720p)"]
    Aud["WASAPI Desktop / App + Anti-Eco Discord"] --> Net
    Enc --> Net["Malha P2P Iroh QUIC (TLS 1.3 + Ed25519)"]
    Net --> Dec["Decoder NV12 + Player WASAPI"]
    Dec --> GL["Shader OpenGL NV12 (Espectador)"]
```

### Rede Mesh P2P Integrada (Sem Radmin ou VPN Terceira)
O ShareXcreen não exige instalação de adaptadores de rede virtuais nem programas externos:
- **Conexão direta P2P (Iroh QUIC):** realiza *UDP hole-punching* automático para conectar amigo a amigo diretamente, sem servidor intermediário de vídeo.
- **Descoberta em Rede Local (LAN Beacon):** amigos na mesma rede local se encontram instantaneamente com latência de ~1 ms.
- **Relay Criptografado de Fallback:** se um firewall/NAT estrito impedir conexão direta, o tráfego usa relay mantendo criptografia ponta a ponta — nenhum intermediário consegue inspecionar vídeo, áudio ou identidade.
- **Buffers Zero-Copy:** pacotes de vídeo codificados são compartilhados entre múltiplos espectadores via `bytes::Bytes`, evitando cópias extras de memória no host.

---

## 🔒 Segurança e Privacidade (Para Você e Seus Amigos)

O ShareXcreen foi projetado para que você e seus amigos possam compartilhar a tela sem preocupações:

1. **100% Código Aberto e Compilado Localmente**
   - Não há executáveis obscuros empacotados com código fechado: todo o código está auditável neste repositório e o `ShareXcreen-Setup.exe` compila os binários diretamente do código-fonte.
2. **Zero Privilégios de Administrador ou Drivers de Kernel**
   - Não instala drivers de rede (`TAP`/`WinTun`), não exige elevação UAC e não cria serviços ocultos em segundo plano — roda 100% em espaço de usuário.
3. **Criptografia Ponta a Ponta (QUIC / TLS 1.3 + Ed25519)**
   - Todo pacote de vídeo, áudio e controle trafega cifrado ponto a ponto entre host e espectador.
4. **Acesso Exclusivo por Convite & Lista de Amigos**
   - O host valida a chave pública **Ed25519** do amigo autorizado e um token de sessão **HMAC-BLAKE3** único para aquela transmissão. Qualquer tentativa de conexão não convidada é descartada antes da troca de mídia.
5. **Privacidade do VIP (`26.x.x.x`)**
   - O endereço virtual exibido em **Hardware** (`VIP 26.x.x.x`) é apenas um identificador determinístico gerado via hash **BLAKE3** da chave pública — ele **não expõe o IP residencial real** na interface.
6. **Dados 100% Locais e Criptografados**
   - Conta, chave privada, foto de perfil e lista de amigos ficam salvos exclusivamente no seu computador em `%APPDATA%\ShareXcreen`:
     - Senha protegida com derivação **Argon2id**.
     - Cofre local cifrado com **XChaCha20-Poly1305**.
     - Sessão persistente protegida via **Windows DPAPI** (vinculada à conta local do Windows).
   - **Zero telemetria externa, zero servidor central de contas e zero coleta de dados.**
7. **Sobre o aviso do Windows SmartScreen**
   - Executáveis independentes sem certificado comercial pago (EV Code Signing) podem acionar o aviso *"O Windows protegeu o computador"*. Como o projeto é aberto, você pode auditar cada linha e compilar diretamente via `cargo build --release`.

---

## 🧱 Arquitetura do Workspace

| Crate | Responsabilidade |
| :--- | :--- |
| **`sxc-core`** | Perfis de resolução/FPS, protocolo binário de controle e mídia, bitrate adaptativo, identidade `Ed25519`, cofre `Argon2id` + `XChaCha20-Poly1305`, lista de amigos e tokens `HMAC-BLAKE3`. |
| **`sxc-capture`** | Captura em VRAM (`ID3D11Texture2D`) via DXGI Desktop Duplication e Windows Graphics Capture (`WGC`), detecção HDR e `HighResFramePacer` (`~0,5 ms`). |
| **`sxc-codec`** | Pipeline GPU zero-readback (`HLSL` HDR → SDR + `ID3D11VideoProcessor` scale/NV12), encoders hardware Media Foundation (`NVENC` / `AMF` / `QSV`) com Simulcast GPU, fallback OpenH264 e decodificação em `NV12`. |
| **`sxc-audio`** | Captura WASAPI *Desktop* e *Process Loopback* com exclusão automática da árvore de processos do Discord + mixer/reprodução no espectador. |
| **`sxc-vpn`** | Malha P2P sobre Iroh QUIC/TLS 1.3, descoberta LAN e geração de identificador `VIP 26.x.x.x`. |
| **`sxc-session`** | Orquestração host/espectador, controle de convites, reconexão automática de abas, adaptação de qualidade (Simulcast) e roteamento zero-copy (`Bytes`). |
| **`sxc-app`** | Interface `eframe`/`egui`, renderizador OpenGL `NV12` (`gl_nv12.rs`), tema Lua/Sol, abas multi-live, instância única, bandeja nativa do Windows e verificador de atualizações. |
| **`sxc-installer`** | Binários nativos de instalação (`ShareXcreen-Setup.exe`), atualização dedicada (`Updater.exe`) e desinstalação (`Uninstall-ShareXcreen.exe`) com interface própria. |

---

## 📄 Licença

Distribuído sob a licença **MIT**. Consulte o arquivo [LICENSE](LICENSE) para mais detalhes.
