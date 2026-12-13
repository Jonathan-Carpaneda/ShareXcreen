# ShareXcreen

Compartilhamento de tela e áudio **P2P (ponto a ponto)** em Rust para Windows, sem servidores intermediários de mídia, com aceleração por hardware (**NVIDIA NVENC** / **AMD AMF**), conversão automática de **HDR / RTX HDR para SDR**, captura isolada de janela igual ao Discord (**Windows Graphics Capture**) e criptografia de ponta a ponta.

---

## Instalação Rápida (Recomendada)

1. Baixe o instalador oficial **`ShareXcreen-Setup.exe`** na página de [**Releases**](https://github.com/Jonathan-Carpaneda/ShareXcreen/releases/latest).
2. Execute o `ShareXcreen-Setup.exe`:
   - Ele **baixa o código-fonte público deste repositório diretamente no seu PC** e compila o aplicativo localmente em modo `--release` (sem baixar binários fechados de terceiros).
   - Se o Rust/Cargo ainda não estiver instalado no Windows, o próprio instalador oferece a instalação automática via `rustup-init` oficial (requer apenas o componente C++ do Visual Studio Build Tools caso ainda não exista no PC).
   - Permite escolher a pasta de instalação, criar atalho na Área de Trabalho e no Menu Iniciar, registrar em *Aplicativos Instalados* do Windows (com desinstalador completo) e ativar inicialização com o Windows se desejar.

### Compilação Manual (para desenvolvedores)

```powershell
git clone https://github.com/Jonathan-Carpaneda/ShareXcreen.git
cd ShareXcreen
cargo build --release --workspace
.\target\release\sharexcreen.exe
```

---

## Como o Aplicativo Funciona

O ShareXcreen foi projetado para substituir serviços centralizados pesados por uma conexão direta entre você e seus amigos:

1. **Rede P2P Integrada (`sxc-vpn` / Iroh QUIC)**
   - Não precisa instalar Hamachi, Radmin VPN, ZeroTier ou abrir portas no roteador manualmente.
   - O ShareXcreen cria uma identidade criptográfica **Ed25519** e estabelece conexão direta via **QUIC** com travessia NAT (*hole punching*). Quando a rede de um dos participantes é muito restritiva, utiliza apenas retransmissão criptografada (*relay* DERP) sem nunca conseguir decifrar o conteúdo.
   - Além da internet, detecta transmissões na rede local (**LAN Beacon**) automaticamente.

2. **Captura de Tela & Janela (`sxc-capture`)**
   - **Tela (Desktop):** usa **DXGI Desktop Duplication** acelerada por GPU, incluindo jogos em tela cheia e monitores **HDR / RTX HDR** (aplicando tone-mapping HDR → SDR em tempo real para não estourar o brilho para quem assiste em monitor SDR).
   - **Programa (Janela):** usa **Windows Graphics Capture (WGC)** — a mesma API moderna usada pelo Discord — para capturar **somente a janela escolhida** isolada (sem vazar outras janelas por cima e preservando a proporção correta sem distorções).

3. **Codec de Vídeo por Hardware + Simulcast Adaptativo (`sxc-codec`)**
   - Detecta automaticamente **NVIDIA NVENC** (`nvEncodeAPI64.dll`), **AMD AMF** (`amfrt64.dll`) ou **Microsoft Media Foundation**, com fallback para software se necessário.
   - Conversão de cores **BGRA → NV12 otimizada em AVX2 SIMD**.
   - **Qualidade adaptativa por espectador (ABR + Simulcast):** cada amigo recebe a qualidade adequada à internet dele sem prejudicar quem tem conexão melhor.

4. **Áudio por Processo + Proteção Anti-Eco do Discord (`sxc-audio`)**
   - No modo **Tela (Desktop)**, compartilha o áudio do sistema; se a proteção anti-eco estiver ativa e o Discord estiver aberto, isola o áudio do Discord para que seus amigos não escutem a própria voz em eco.
   - No modo **Programa (Janela)**, captura **apenas o áudio daquele aplicativo específico** via WASAPI Process Loopback (Windows 10/11).
   - Todo espectador entra na live **com o áudio inicialmente mutado** e conta com controle de volume individual (inclusive editável em `%`).

---

## Segurança e Privacidade (Para quem quer ter 100% de tranquilidade)

Se alguém te enviou este programa ou você está avaliando antes de instalar, veja exatamente o que ele faz e o que ele **não** faz:

- **100% Código Aberto e Auditável:** todo o código-fonte do aplicativo e do instalador está neste repositório. Como o `ShareXcreen-Setup.exe` clona este repositório e compila o código diretamente na sua máquina com `cargo build --release`, você tem garantia total de que o executável rodando é exatamente o código que está publicado aqui.
- **Zero privilégios de Administrador / Zero Drivers de Kernel:** o ShareXcreen roda inteiramente em modo de usuário normal (`HKCU`), **não** instala drivers virtuais de rede, **não** instala serviços ocultos do Windows e **não** modifica arquivos de sistema.
- **Criptografia de Ponta a Ponta:** todo tráfego de vídeo, áudio e controle trafega dentro de túnel **QUIC / TLS 1.3** autenticado pelas chaves públicas **Ed25519** dos participantes. Nenhum servidor externo tem a chave para ver sua tela ou ouvir seu áudio.
- **Acesso Exclusivo por Convite e Allowlist:** mesmo que alguém descubra um código antigo ou endereço virtual, só consegue entrar quem possuir o convite válido daquela sessão (`sxc-invite://` + token temporário verificado com HMAC-BLAKE3) **e** estiver autorizado na lista do host. Você vê exatamente quem está assistindo na lista de espectadores.
- **Sobre o `VIP 26.x.x.x` (Não é seu IP real!):** o endereço exibido em *Hardware -> Rede Virtual P2P (VIP)* (por exemplo `26.60.174.221`) **não revela seu IP público de internet nem o IP da sua rede local**. Ele é apenas um identificador visual gerado matematicamente via hash **BLAKE3** da sua chave pública Ed25519 dentro da faixa virtual `26.0.0.0/8`.
- **Dados apenas locais (Zero Telemetria):** não existe conta na nuvem, nem banco de dados externo, nem coleta de métricas/rastreamento. Sua conta local, cofre criptografado (**Argon2id + XChaCha20-Poly1305**) e sessão salva (**Windows DPAPI** vinculada ao seu usuário do Windows) ficam exclusivamente em `%APPDATA%\ShareXcreen`. Ao desinstalar, você pode remover inclusive essa pasta com um clique.
- **Sobre avisos do Windows Defender / SmartScreen:** como este é um projeto open-source independente sem certificado comercial EV pago da Microsoft, o Windows SmartScreen pode exibir a tela *"O Windows protegeu o computador"* na primeira execução de executáveis baixados da internet (`Mais informações -> Executar assim mesmo`). Isso ocorre por ausência de reputação de assinatura paga, não por conteúdo malicioso — e você sempre pode inspecionar e compilar o projeto manualmente pelo `cargo build --release`.

---

## Arquitetura do Workspace

| Crate | Responsabilidade |
| :--- | :--- |
| [`crates/sxc-core`](crates/sxc-core) | Protocolo de pacotes, cofre criptográfico (Argon2id / XChaCha20-Poly1305 / Ed25519 / BLAKE3), perfis e controlador ABR |
| [`crates/sxc-capture`](crates/sxc-capture) | Captura de monitor (DXGI + HDR→SDR), captura isolada de janela (WGC + PrintWindow fallback) |
| [`crates/sxc-codec`](crates/sxc-codec) | Detecção automática NVENC/AMF/MFT, conversão SIMD AVX2 BGRA↔NV12 e encode/decode H.264/HEVC |
| [`crates/sxc-audio`](crates/sxc-audio) | Captura WASAPI desktop/processo, isolamento anti-eco do Discord, jitter buffer e reprodução |
| [`crates/sxc-vpn`](crates/sxc-vpn) | Túnel P2P QUIC (Iroh), allowlist criptográfica, convites assinados e descoberta LAN |
| [`crates/sxc-session`](crates/sxc-session) | Orquestração em tempo real de host, múltiplos espectadores e camadas de qualidade (simulcast) |
| [`crates/sxc-app`](crates/sxc-app) | Interface gráfica principal (`eframe`/`egui`), gerenciamento de amigos e bandeja nativa do Windows |
| [`crates/sxc-installer`](crates/sxc-installer) | Instalador e desinstalador nativo em Rust (`ShareXcreen-Setup.exe`) com compilação direto do GitHub |

---

## Licença

Distribuído sob a licença [MIT](LICENSE).
