## Novidades da versão v0.2.2

### Rede & Estabilidade em CGNAT / Internet Real (`sxc-vpn` / `sxc-core` / `sxc-session`)
- **Fim do bufferbloat de 6.000+ ms no QUIC:** janelas de fluxo configuradas (`256 KiB` por stream / `512 KiB` por conexão + `keep-alive` a cada 3 s para manter o mapeamento NAT), impedindo acúmulo de segundos de vídeo atrasado em rotas CGNAT/Relay sem limitar conexões P2P rápidas (40+ Mbps).
- **Prioridade de Controle e Áudio sobre Vídeo:** streams QUIC de controle (`Ping/Pong`, `Keyframe`, qualidade) e áudio agora têm prioridade máxima (`100` e `50` vs. `0` do vídeo), evitando atraso no áudio e falsos picos de ping.
- **Descarte inteligente por GOP (Host e Espectador):** em congestionamento, descarta P-frames órfãos até o próximo keyframe limpo (com pedido automático de keyframe controlado), eliminando travamentos e quedas em cascata de FPS.
- **ABR e Simulcast conscientes de Relay:** detecta travamentos de escrita QUIC (`write_stall`) e rotas em **Relay Criptografado**, limitando o teto de bitrate temporariamente (até 4,5 Mbps no Alta / transição rápida para Eco 720p) e liberando banda total automaticamente assim que a conexão fecha em **P2P Direto**.

### Telemetria do Espectador (`sxc-session` / `sxc-app`)
- **Contador de FPS real decodificado:** mede os quadros realmente decodificados na tela, em vez de pacotes chegando em rajada na rede.
- **Indicador de rota na pílula do player:** exibe `LAN`, `P2P` ou `Relay` ao lado de FPS, Mbps e ms para identificação rápida da conexão.
