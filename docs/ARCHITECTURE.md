# Arquitetura — MultiDive AI

## Visão geral

O MultiDive AI é um agente de desktop **leve**, escrito em **Rust**, com casca
**Tauri 2 + WebView2** e foco principal em **Windows**. A experiência segue os
princípios públicos do Skydive: ver a tela continuamente, ouvir/entender pedidos
por voz ou texto, agir rápido, mostrar o que está fazendo e deixar o usuário
assumir o controle a qualquer momento — mas conversando com modelos em nuvem
como **DeepSeek** e com modelos locais opcionais.

O projeto é escrito do zero (clean-room). Os projetos de referência serviram
apenas para estudar ideias de arquitetura, segurança e UX.

## Princípios

1. **Windows primeiro, portátil por desenho.** Chamadas de sistema ficam atrás de
   traits em `mda-platform`; o núcleo não depende de APIs Windows.
2. **Leve por padrão.** Sem Electron, sem Python embutido. UI em Vite/TypeScript
   sobre WebView2; Rust no núcleo; recursos locais pesados são features opcionais.
3. **Segurança fail-closed.** Preview/Dry-run por padrão, confirmação para ações
   sensíveis/destrutivas, `Esc` duas vezes, input do usuário interrompe o agente.
4. **Streaming em tempo real.** Captura change-gated, transcrição parcial e
   comandos executados enquanto o modelo ainda escreve.
5. **Privacidade.** Frames e áudio ficam em memória por padrão; nenhum upload sem
   consentimento explícito; chaves nunca em texto puro no repositório.

## Camadas

```text
┌──────────────────────────────────────────────────────────────┐
│  src/ (Vite + TypeScript)                                    │
│  Janela principal + overlay transparente + configurações     │
├──────────────────────────────────────────────────────────────┤
│  src-tauri/ (Tauri 2 + WebView2)                             │
│  IPC commands, tray, atalhos, janelas, estados da sessão     │
├──────────────────────────────────────────────────────────────┤
│  crates/mda-core                                             │
│  Ações, respostas, coordenadas normalizadas 0..1000, parser  │
├───────────────────┬──────────────┬──────────────┬────────────┤
│ mda-safety        │ mda-provider │ mda-ocm      │ mda-platform │
│ risco/regras      │ DeepSeek SSE │ ponte CLI OCM│ traits de SO │
└───────────────────┴──────────────┴──────────────┴────────────┘
```

### `mda-core`
- Tipos compartilhados: `Action`, `ActionKind`, `ModelResponse`, `Point`.
- Coordenadas normalizadas 0..1000 independentes de resolução/DPI.
- Parser de ações em JSON/blocos e validação de limites.

### `mda-safety`
- Regras locais de negação (comandos destrutivos, senhas, padrões Windows como
  `del /s /q`, `format`, `powershell -enc`, `rm -rf`).
- Classificação `Ok | Sensitive | Destructive | Blocked` e ações confirmáveis.
- `SafetyGate`: batch → (allowed, held), confirmação fail-closed quando não há aprovador.
- Extensível com decisor de risco opcional com timeout e fallback heurístico local.

### `mda-provider`
- Cliente OpenAI-compatible com streaming SSE incremental.
- **DeepSeek**:
  - base `https://api.deepseek.com`;
  - `deepseek-flash` (V4.1-Flash-1214) é o modelo de visão/planner;
  - `deepseek-v4-pro` é rejeitado para planejamento de tela (text-only);
  - `thinking: { "type": "disabled" }` para latência previsível;
  - payload multimodal com `image_url` data URI JPEG/PNG.
- Parsing incremental de SSE tolerante a chunks UTF-8 e linhas divididas; comandos
  são extraídos e executados à medida que ficam completos.
- Ollama/LM Studio entram como OpenAI-compatible; catálogo de modelos futuramente
  filtra `input_modalities` contendo `"image"`.

### `mda-ocm` — ponte com o opencode-master
- Wrapper tipado para o CLI `ocm` com allowlist de comandos de leitura/gestão
  (`doctor`, `list`, `models`, `tools`, `skills`, `rules`, `mcp`, `memory`,
  `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`, `secrets exec`).
- Operações de maior impacto exigem aprovação explícita; saída é redigida.
- Perfil de app para abrir o OpenCode/OCM e executar `/orchestrate`, `/plan` etc.
- MCP bidirecional: o MultiDive expõe `observe/act/run/stop` para agentes OCM e
  pode delegar tarefas ao OCM via CLI/MCP.

### `mda-platform` — portabilidade
Traits para:
- `ScreenCapture` (WGC + D3D11/WIC no Windows; ScreenCaptureKit no macOS; portal/PipeWire ou X11 no Linux)
- `InputDriver` (SendInput no Windows; CGEvent no macOS; XTest/portais no Linux)
- `Accessibility` (UIA no Windows; AX no macOS; AT-SPI no Linux)
- `AudioCapture` / `Transcription` (WASAPI/CoreAudio/PulseAudio via `cpal`)
- `Overlay` (janela transparente Tauri/WebView2; WKWebView/WebKitGTK no futuro)
- `SecretStore` (Credential Manager/DPAPI; Keychain; libsecret)
- `InputMonitor` (hooks de teclado/mouse para `Esc` duas vezes e takeover)

## Fluxo da sessão

1. Usuário digita ou fala; STT parcial pode iniciar a interpretação antes do fim.
2. Captura contínua mantém um ring buffer change-gated (ex.: 4 fps, JPEG q70–82,
   lado maior 1280–1440); comandos instantâneos locais rodam sem chamar o modelo.
3. O planner (DeepSeek `deepseek-flash`) recebe frames + contexto + histórico e
   responde em streaming com uma linha/ação por vez.
4. Cada ação passa pelo `mda-safety` (regras + risco + confirmação se necessário);
   comandos completos são executados imediatamente e um frame novo realimenta o modelo.
5. Qualquer input do usuário cancela o batch atual; `Esc` duas vezes encerra tudo.
6. Overlay desenha anel/alvo/anotações; barra mostra narração, status e botão Stop.

## Segurança e privacidade

- Modelo nunca pode aprovar a si mesmo; confirmação vem do usuário/UI.
- Bloqueio de `type` em campos de senha e comandos destrutivos; modo `Preview` não
  injeta input; `Drive` exige consentimento explícito.
- Chaves apenas em env ou cofre do SO; saída de CLI redigida; logs de auditoria sem segredos.
- Sem gravação de tela/áudio por padrão; retenção opcional de transcrição/resumo
  apenas para diagnóstico local.
- Config de diretório de trabalho (`multidive.toml`) não pode alterar provider,
  endpoint, safety ou cofre — espelha o modelo de confiança do Freefall.

## Empacotamento

- Windows: Tauri bundler gerando NSIS (per-user) e MSI/WiX; assinatura Authenticode;
  atualização opcional assinada; alvo de instalador leve (sem runtime extra além do WebView2 do sistema).
- macOS (fase futura): `.app`/`.dmg` universal, entitlements de Screen Recording/Accessibility,
  notarização e WKWebView.
- Linux (fase futura): AppImage/deb, WebKitGTK, X11 primeiro e suporte Wayland via portal.

## Testes

- Unitários Rust: parser, safety rules, payload DeepSeek, SSE incremental, allowlist OCM.
- Integração: provedor fake + desktop fake; fixture de janela Windows para captura/UIA/SendInput.
- Windows CI: type-check + testes de plataforma em desktop real quando habilitado.
- Frontend: `tsc --noEmit` + build Vite; smoke visual/manual.
- Segurança: `cargo audit`/`cargo deny`, revisão dedicada de regras de risco e privilégios.

## Riscos conhecidos

- Captura/overlay/input no Windows variam entre apps GPU/Chromium, DPI e privilégios
  elevados; WGC + fallback + testes em janela real são obrigatórios.
- Latência de nuvem (DeepSeek) é variável; mitigar com captura change-gated, downscale,
  comandos locais instantâneos, streaming incremental e decisor rápido local.
- Portar macOS/Linux não é apenas recompilar: captura, permissões, acessibilidade e
  injeção de input exigem backends nativos por SO (ver `docs/ROADMAP.md`).

Veja a versão em inglês em [`docs/en/ARCHITECTURE.md`](en/ARCHITECTURE.md).
