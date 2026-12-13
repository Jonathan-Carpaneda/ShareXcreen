## Novidades da versão v0.1.3

### Aplicação Principal (`sharexcreen.exe`)
- **Reconexão automática quando o host volta ao vivo:** se o host encerrar a transmissão e você mantiver a aba dele aberta no topo, o ShareXcreen passa a aguardar em segundo plano e **reconecta automaticamente** assim que o host voltar a transmitir — preservando seu volume, mudo e preferência de qualidade (`Auto`, `Alta` ou `Eco 720p`).
- **Indicador visual na aba do topo:** bolinha **amarela** pulsando enquanto aguarda o host voltar ao vivo, **verde** quando a live está conectada e **cinza** caso o acesso tenha sido revogado ou a senha rejeitada.
- **Segurança preservada:** amigos removidos da lista de convidados continuam bloqueados criptograficamente via Ed25519 e não reconectam.
- **Versão & Atualizações na aba Hardware:** painel dedicado mostrando a versão instalada, status de atualização em tempo real, botão **"Verificar atualizações"** e botão **"Atualizar agora"** sempre acessível (mesmo se o banner do topo tiver sido fechado).

### Instalador, Atualizador e Desinstalador (`ShareXcreen-Setup.exe` / `Updater.exe` / `Uninstall-ShareXcreen.exe`)
- **Atualização contínua para v0.1.3:** quem estiver na `v0.1.2` detecta esta versão automaticamente no banner do topo e na aba **Hardware**, podendo atualizar com um clique via `Updater.exe` mantendo conta, foto e lista de amigos.
