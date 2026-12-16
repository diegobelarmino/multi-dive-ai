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
├───────────────────┴──────────────┴──────────────┴────────────┤
│ mda-session · prompt do planner + loop dry-run em streaming  │
└──────────────────────────────────────────────────────────────┘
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
- **Clientes HTTP/SSE reais** (`client.rs` e `client_async.rs`):
  - `DeepSeekClient` (bloqueante, `ureq` 2 + rustls) mantido para uso síncrono e seus
    testes; `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio) é usado pelo plano
    dry-run no Tauri para descartar o stream em cancelamento/parada.
  - Ambos: `Authorization: Bearer` a partir de `DEEPSEEK_API_KEY`,
    `StreamAction::{Continue,Stop}` e callbacks `StreamChunk`.
  - O cliente async recebe `user_cancel` e `session_stop` (`AtomicBool`) e checa os dois
    ao menos a cada 25 ms enquanto espera headers, chunks ou corpo de erro, soltando a
    resposta em voo (testes com servidor mock loopback travado provam retorno <450 ms).
  - URL: HTTPS para hosts remotos; HTTP simples só em loopback (`127.0.0.1`,
    `localhost`, `[::1]`); redirects desabilitados.
  - Limites: deadline total igual ao timeout do cliente (60 s no Tauri; padrão 90 s no
    provider), 2 MiB de resposta e 1 MiB de buffer SSE; corpo de erro limitado a 4 KiB
    e 300 chars; erros sanitizados (chave, `Bearer` e `sk-...` redigidos).
  - Testes com servidor TCP mock local.
- Parsing incremental de SSE tolerante a chunks UTF-8 e linhas divididas; comandos
  são extraídos e executados à medida que ficam completos.
- Ollama/LM Studio entram como OpenAI-compatible; catálogo de modelos futuramente
  filtra `input_modalities` contendo `"image"`.

### `mda-session` — loop dry-run
- Prompt de sistema estrito e `build_dry_run_messages(goal, screenshot_jpeg, history)`
  (objetivo limitado a 4000 chars; JPEG opcional em data URI).
- `PlannerTransport` abstrai o transporte (no Tauri, um transporte de canal `mpsc`
  recebe os chunks da tarefa de rede; testes usam transporte fake). `flush_trailing()`
  permite que transporte interrompido retorne `false`, evitando sintetizar ações
  pendentes do parser após cancelamento/parada.
- `run_dry_run` (e `run_dry_run_messages`, com mensagens pré-montadas) consome os chunks
  em streaming, ignora deltas de raciocínio, alimenta o `ActionStreamParser` e
  classifica cada ação com o `SafetyGate`, gravando
  `DryRunStep { sequence, action, risk, verdict }`.
- Limites: 24 passos e 48 mil chars de stream; para em `done`/`ask`, nos limites, em
  callback `false`/cancelamento ou em `[DONE]`. Nunca injeta input no desktop.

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

### Fluxo do plano dry-run (fase 1 implementada)

1. O usuário digita o objetivo e clica em **Plano DeepSeek** — nada é enviado
   automaticamente.
2. Screenshot é **opt-in** (switch desligado por padrão): quando ligado, reutiliza o
   JPEG da percepção ao vivo se o loop estiver rodando; caso contrário faz uma captura
   única. Nunca reaproveita frame em cache de uma sessão parada; `stop_perception` e a
   saída do worker limpam o frame/evento em memória.
3. Prompt + histórico + objetivo (+ JPEG) seguem para `POST /chat/completions` com
   streaming SSE pelo `DeepSeekAsyncClient` (`thinking` desligado, deadline de 60 s,
   limites de 2 MiB/1 MiB, erros sanitizados). A chave vem apenas de `DEEPSEEK_API_KEY`.
   Cancelamentos são checados antes da captura, durante/após a captura e antes do envio;
   cancelar antes do envio retorna um `PlanOutcome` cancelado sem upload.
4. A tarefa de rede roda no runtime async e envia os chunks por um canal `mpsc` para o
   worker de sessão (`run_dry_run_messages`, em thread bloqueante). O `ActionStreamParser`
   processa o stream de forma incremental e cada ação é classificada pelo `SafetyGate` em
   modo dry-run (`preview_only=false` só para manter a classificação informativa; nenhuma
   ação é executada).
5. Cada passo vira um evento `plan://step` para a lista na UI, identificado por `planId`
   e `clientToken` (token por execução gerado no frontend, que filtra eventos pelo token e
   deduplica por sequência); ao final o comando retorna `PlanOutcome` (passos, narrativa
   truncada em 4000 chars, motivo de término, flags de truncado/cancelado). Um `Done`/`Ask`
   final ou parada de callback liga `session_stop`, descartando a resposta de rede em
   ~25 ms; `run_dry_run_plan` é single-flight (o guard só é liberado quando o worker de
   sessão termina) e `cancel_dry_run` interrompe o plano ativo.
6. Nenhum input é injetado no desktop e frames não são logados nem gravados.

## Segurança e privacidade

- Modelo nunca pode aprovar a si mesmo; confirmação vem do usuário/UI.
- Bloqueio de `type` em campos de senha e comandos destrutivos; modo `Preview` não
  injeta input; `Drive` exige consentimento explícito.
- Chaves apenas em env ou cofre do SO; saída de CLI redigida; logs de auditoria sem segredos.
  Hoje o plano dry-run lê somente `DEEPSEEK_API_KEY`; a UI do Credential Manager/DPAPI
  permanece como passo futuro.
- Sem gravação de tela/áudio por padrão; retenção opcional de transcrição/resumo
  apenas para diagnóstico local. O plano dry-run usa screenshot opt-in (padrão
  desligado), mantém frames só em memória e sanitiza/trunca erros do provider.
- Um plano dry-run por vez; `Cancelar` sinaliza parada ao transporte (cliente async
  descarta o stream em ~25 ms, sem esperar socket/headers) e o registro ativo é liberado
  quando o worker de sessão termina, mesmo em erro. Cancelar antes do envio não manda
  frame nem texto.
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
- Clientes DeepSeek HTTP/SSE (bloqueante e async) com servidor TCP mock local (limites de
  bytes, deadline, redirects, sanitização de erros, cancelamento em servidor travado <450 ms)
  e loop dry-run com transporte fake.
- Integração: provedor fake + desktop fake; fixture de janela Windows para captura/UIA/SendInput.
- Windows CI: type-check + testes de plataforma em desktop real quando habilitado.
- Frontend: `tsc --noEmit` + build Vite; smoke visual/manual.
- Segurança: `cargo audit`/`cargo deny`, revisão dedicada de regras de risco e privilégios.

## Riscos conhecidos

- Captura/overlay/input no Windows variam entre apps GPU/Chromium, DPI e privilégios
  elevados; WGC + fallback + testes em janela real são obrigatórios.
- Latência de nuvem (DeepSeek) é variável; mitigar com captura change-gated, downscale,
  comandos locais instantâneos, streaming incremental e decisor rápido local. O plano
  dry-run tem deadline de 60 s e limites de bytes; streams longos são truncados.
- Portar macOS/Linux não é apenas recompilar: captura, permissões, acessibilidade e
  injeção de input exigem backends nativos por SO (ver `docs/ROADMAP.md`).

Veja a versão em inglês em [`docs/en/ARCHITECTURE.md`](en/ARCHITECTURE.md).
