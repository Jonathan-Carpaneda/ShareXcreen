## Novidades da versão v0.2.1

### Host: Frame Pacer de Alta Precisão (`sxc-capture` / `sxc-session`)
- **Cravado em 60 FPS e 120/144+ FPS (modo Nativo):** substituído o `sleep` padrão do Windows (~15,6 ms de granularidade) pelo timer de alta resolução do kernel (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) com compensação automática de drift, mantendo uso extra de CPU em ~0%.
- **Economia em tela parada preservada:** quadros estáticos duplicados continuam reduzindo a taxa de envio normalmente para economizar banda e GPU.

### Espectador: Renderização NV12 direto na GPU (`sxc-codec` / `sxc-app`)
- **Zero conversão `NV12 → RGBA` na CPU:** o decoder de vídeo entrega os planos NV12 (`Y` + `UV`) diretamente para um shader OpenGL (`eframe::glow`) no viewer, realizando a conversão BT.601 → RGB na placa de vídeo.
- **62% menos banda de textura:** reduz o tráfego de pixels enviado da RAM para a GPU a cada quadro — com fallback automático para RGBA caso algum driver não suporte o shader.

### Hotfix (Instalador & Documentação)
- **Espaço livre do disco em tempo real (`ShareXcreen-Setup.exe` / `Updater.exe`):** exibe a unidade selecionada (`Disco C:`, `D:`, etc.), espaço livre/total, barra visual de uso e atualização imediata ao mudar a pasta.
- **Transparência de armazenamento:** informa na tela inicial e nas opções que a instalação usa **~4.0 GB temporários** durante a compilação (removidos automaticamente ao concluir) e ocupa apenas **~45 MB** após instalado.
- **Proteção contra disco cheio:** alerta quando há menos de **6.0 GB** livres e bloqueia o início da instalação/atualização se houver menos de **4.0 GB** livres.
- **README atualizado:** novo cabeçalho com logo oficial vetorial e documentação completa da v0.2.1.
