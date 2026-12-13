## Novidades da versão v0.1.2

### Aplicação Principal (`sharexcreen.exe`)
- **Instância única com foco automático:** ao abrir o ShareXcreen novamente enquanto ele já está rodando (inclusive minimizado na bandeja do Windows), o app não abre uma segunda janela duplicada — ele traz automaticamente a janela já aberta para frente.
- **Verificador de atualizações integrado ao GitHub:** ao abrir o aplicativo, o ShareXcreen verifica discretamente a última release publicada no GitHub (`releases/latest`). Se existir versão mais nova, exibe uma barra flutuante no topo com os botões **"Atualizar agora"** e **`X`** (caso prefira dispensar e continuar usando normalmente).
- **Integração direta com o `Updater.exe`:** ao clicar em **"Atualizar agora"**, o app abre o atualizador dedicado e fecha a janela atual com segurança para aplicar a atualização.
- **Versão & Atualizações na aba Hardware:** novo painel dedicado mostrando a versão instalada, o status de atualização em tempo real, botão **"Verificar atualizações"** e botão **"Atualizar agora"** sempre acessível (mesmo que o banner do topo tenha sido fechado).

### Instalador, Atualizador e Desinstalador (`ShareXcreen-Setup.exe` / `Updater.exe` / `Uninstall-ShareXcreen.exe`)
- **Novo executável dedicado `Updater.exe`:** instalado junto com o aplicativo em `%LOCALAPPDATA%\ShareXcreen\Updater.exe` (e também disponível na release). Ele encerra/aguarda o app com segurança, baixa a versão mais recente do GitHub, recompila em modo Release e atualiza o registro no Windows preservando sua conta, foto e lista de amigos.
- **Correção no `Uninstall-ShareXcreen.exe`:** agora o executável detecta automaticamente pelo próprio nome que deve abrir diretamente em modo **Desinstalador** ao clicar duas vezes no Windows Explorer (sem precisar de parâmetros de linha de comando).
- **Correção visual no log do instalador:** corrigido o quadro de *"Ver log da compilação"* para preencher 100% da largura com quebra automática de linha.
