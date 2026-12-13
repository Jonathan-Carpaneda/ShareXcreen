## Novidades da versão v0.1.4

### Correções de Atualização (`sharexcreen.exe` / `Updater.exe`)
- **Encerramento limpo ao clicar em "Atualizar agora":** corrigido o problema em que o recurso *"Minimizar para a bandeja"* interceptava o fechamento do aplicativo e mantinha o `sharexcreen.exe` escondido em segundo plano, causando erro de arquivo em uso (`os error 32`) no `Updater.exe`.
- **`Updater.exe` mais resiliente no Windows:** o atualizador agora encerra instâncias travadas automaticamente antes de substituir o executável, utiliza substituição segura via renomeação (`*.exe.old`) e também atualiza o próprio `Updater.exe` e `Uninstall-ShareXcreen.exe` durante o processo.

### Novidades incluídas da v0.1.3
- **Reconexão automática quando o host volta ao vivo:** se o host encerrar a transmissão e o espectador mantiver a aba do topo aberta, o app aguarda em segundo plano e **reconecta automaticamente** quando o host volta a transmitir — preservando volume, mudo e qualidade (`Auto`, `Alta` ou `Eco 720p`), com bolinha **amarela** na aba enquanto reconecta.
- **Versão & Atualizações na aba Hardware:** painel dedicado mostrando a versão atual, status em tempo real e botões **"Verificar atualizações"** / **"Atualizar agora"**.
