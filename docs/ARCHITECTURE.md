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
│  Janela principal + HUD flutuante + overlay transparente     │
├──────────────────────────────────────────────────────────────┤
│  src-tauri/ (Tauri 2 + WebView2)                             │
│  IPC commands, tray, atalhos, janelas, estados da sessão     │
├──────────────────────────────────────────────────────────────┤
│  crates/mda-core                                             │
│  Ações, respostas, coordenadas normalizadas 0..1000, parser  │
├───────────────────┬──────────────┬──────────────┬────────────┤
│ mda-safety        │ mda-provider │ mda-ocm      │ mda-platform │
│ risco/regras      │ DeepSeek SSE │ OCM CLI/preset│ traits de SO │
├───────────────────┴──────────────┴──────────────┴────────────┤
│ mda-session · prompt do planner + loop dry-run em streaming  │
├──────────────────────────────────────────────────────────────┤
│ mda-mcp · servidor MCP local (JSON-RPC, HTTP loopback/stdio) │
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
- **STT de voz** (`stt.rs`): `SttConfig`/`SttProvider` com OpenAI (padrão:
  `https://api.openai.com/v1/audio/transcriptions`, modelo `whisper-1`,
  `Authorization: Bearer`) e ElevenLabs (`https://api.elevenlabs.io/v1/speech-to-text`,
  modelo `scribe_v1`, `xi-api-key`). Provider por `MDA_STT_PROVIDER`, overrides opcionais
  `STT_API_URL`/`STT_MODEL`; chave por precedência `STT_API_KEY` →
  `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → cofre do Windows (`MultiDiveAI/SttApiKey`).
  Chave validada (8–512 chars, sem espaços/controle), nunca logada/ecoada (`Debug` redige);
  URL HTTPS remoto/HTTP só loopback, sem userinfo/query/fragmento, sem redirects, timeout de
  10 s de conexão/30 s total, limites de 4 MiB no request / 512 KiB na resposta / 4 KiB no
  corpo de erro, erros sanitizados (inclusive tokens GitHub); multipart e parser puros,
  transcript vazio rejeitado e limitado a 4000 chars; buffers multipart/WAV zerados. Testes
  usam servidores TCP mock locais (sem chamar a API real).
- **Voz offline e download** (`stt.rs` `transcribe_local_whisper`, `download.rs`):
  `transcribe_local_whisper(port, inference_path, wav)` envia multipart em memória (`file` /
  `audio.wav`, `response_format=json`, `temperature=0.0`) para
  `http://127.0.0.1:<porta>{inference_path}` com redirects desligados, timeouts/limites,
  parser e sanitização de erros, limite de 4000 chars e buffers zerados (nada é gravado em
  disco). `inference_path` é validado: `/inference` (compatibilidade) ou o caminho
  aleatório por execução `/inference-<16 hex>` gerado no lançamento do `whisper-server.exe`
  (`--inference-path`), rejeitando qualquer outro valor antes de qualquer rede. `download.rs` baixa engine/modelos de URLs
  HTTPS fixas e fixadas (zip oficial whisper.cpp `b5907/whisper-bin-x64.zip` e modelos GGML
  do HuggingFace `ggml-base-q5_1.bin` 59.707.625 B, `ggml-small-q5_1.bin` 190.085.487 B,
  `ggml-large-v3-turbo-q5_0.bin` 574.041.195 B): HTTPS remoto ou HTTP só loopback (testes),
  sem query/fragmento/userinfo, redirects(5) para URLs fixas, timeouts de conexão/leitura/
  escrita, chunks de 64 KiB, validação de tamanho exato, `<arquivo>.part` + rename atômico,
  limpeza/cancelamento, progresso em chunks e erros sanitizados.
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

### `mda-mcp` — servidor MCP local
- Núcleo JSON-RPC 2.0 independente de transporte/UI: `initialize` (protocolo
  `2025-06-18`, nome `multidive-ai`), `ping`, `tools/list`, `tools/call` e notificações;
  `AgentBackend` é implementado pela app Tauri.
- Ferramentas: `observe` (modo, percepção, alvo e resumo do plano sem segredos/tokens),
  `screenshot` (captura nova em memória, respeita modo privado e apps excluídos, nunca
  logada/cacheada/persistida), `act` (executa só um passo de plano criado/aprovado na UI
  pelo mesmo `execute_plan_step`; planos gerados via MCP `run_goal` são dry-run only e
  `act` os recusa — a UI não carrega planos de origem MCP, então para executar é preciso
  gerar o plano na UI do MultiDive AI, e planos da UI podem ser executados por quem tiver
  o `clientToken` emitido por ela; sem campos de
  confirmação e nunca se autoconfirma — sensível/destrutivo retorna `needs_confirmation`
  sem token/nonce e a confirmação ocorre só na UI; só limpa o pending quando
  plano/sequência/nonce coincidem; Preview/Guide/Blocked/modo privado continuam
  bloqueados), `run_goal` (só gera plano dry-run, sem executar, marca origem MCP e devolve
  `clientToken` não secreto), `status` (somente leitura, sem segredos/tokens) e `stop`
  (aciona a parada global).
- Transporte HTTP/1.1 em loopback (`http://127.0.0.1:<porta efêmera>/mcp`), com bearer
  token validado (16+ chars, comparação em tempo constante, nunca logado/ecoado/exposto no
  status), limites de 1 MiB de corpo / 8 KiB de headers, deadline de 5 s
  (`CONNECTION_DEADLINE`) limitando a leitura da conexão (headers/corpo) e timeout de
  socket de 2 s para leitura/escrita, `Cache-Control: no-store` +
  `X-Content-Type-Options: nosniff`, sem CORS permissivo e tratamento de erro de parse
  (401 antes de rotas, 404/405/400 coerentes).
- `dispatch_request` checa shutdown antes de despachar o handler e suprime a resposta
  (503) se o shutdown for observado durante a chamada; uma chamada de backend já
  despachada não é limitada pelo deadline de 5 s — roda em worker destacado com seus
  próprios limites (ex.: `run_goal` usa o timeout de 60 s do provider; execução limitada
  pelas ações) e pode sobreviver ao `stop_mcp_server` até esse limite.
- Conexões atendidas em worker threads concorrentes limitadas (máximo 8 ativas; acima disso
  o accept loop responde 503 estático com os headers de hardening); accept loop nonblocking
  com polling de shutdown a cada 10 ms, panic de worker isolado com `catch_unwind` (fecha só
  aquela conexão) e erros de configuração de socket fecham a conexão;
  `LoopbackHttpServer::drop` sinaliza shutdown e junta só a thread de accept, destacando
  workers em voo; `stop_mcp_server` é async e derruba o servidor em `spawn_blocking`.
- `serve_stdio` existe como biblioteca para stdio delimitado por linhas, mas o transporte
  da app é o HTTP; não é exposto como comando Tauri.

### `mda-ocm` — ponte com o opencode-master
- Wrapper tipado para o CLI `ocm` com allowlist de comandos de leitura/gestão
  (`doctor`, `list`, `models`, `tools`, `skills`, `rules`, `mcp`, `memory`,
  `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`, `secrets exec`).
- Operações de maior impacto exigem aprovação explícita em duas etapas
  (`run_ocm_command`: nonce de uso único de 10 s vinculado aos argumentos exatos; saída
  redigida; `secrets reveal`/`--reveal`/`--value*` sempre negados).
- `classify_args` é fail-closed: comandos desconhecidos são `Denied`; comandos mistos
  (`rules`, `skills`, `mcp`, `worktree`) só são `Allow` sem argumentos ou com subcomando de
  leitura (`SAFE_READ_SUBCOMMANDS`) e todos os tokens seguintes em `SAFE_READ_FLAGS`; os
  demais (outro posicional/flag desconhecida) viram `RequiresApproval`. Comandos de leitura
  (`READ_ONLY_COMMANDS`) só são `Allow` sem argumentos ou apenas com `SAFE_READ_FLAGS`;
  qualquer outro argumento exige aprovação.
- Helpers puros de automação: enum `OcmAutomationProfile` (`orchestrate`/`plan`) e
  `build_ocm_slash_command` (rejeita caracteres de controle/bidi/formatação, objetivo
  limitado a 1000 chars); `validate_project_dir_raw`/`resolve_project_dir` (caminho
  absoluto em unidade local, rejeita UNC/dispositivo/controle/linha longa; remove o
  prefixo verbatim `\\?\C:\...` -> `C:\...`, rejeita `\\?\UNC\...`/`\\?\Volume{...}` e
  revalida que o caminho canônico é local, absoluto e não-UNC);
  `validate_mcp_loopback_url` (esquema http, host minúsculo `127.0.0.1`/`localhost`/
  `[::1]`, porta 1..65535, caminho exato `/mcp`, sem userinfo/query/fragmento);
  `validate_mcp_token` (16..=512, sem espaços/controle/aspas); `build_ocm_mcp_preset`
  para o servidor `multidive` com `Authorization: Bearer <token>` e `Debug` redigido que
  nunca imprime o token, além de `redact_ocm_mcp_config_json`. A validação de tarefa também
  rejeita separadores Unicode `U+2028`/`U+2029` e faixas de formatação invisível/bidi da
  categoria `Cf` (listadas em `is_unsafe_task_char`, incluindo `U+13440..=U+13455`).
- Resolução de programas (`resolve_npm_program_detailed`, `resolve_opencode_program_detailed`,
  `resolve_ocm_program_detailed`, `invalidate_npm_prefix_cache`): procura em env/PATH/prefixo
  do npm, sem shell; usada pelo status de runtime, instalador e runner nativo. As versões
  fixadas do autoatendimento são `@opencode/cli@2.5.1` e `opencode-master@0.12.0`.
- A UI/backend usam esses helpers para o perfil de janela (digitação de `/orchestrate`/
  `/plan` + Enter no modo Drive, com confirmação em duas etapas), o preset OCM do
  servidor MCP local, a instalação global via npm (confirmação em duas etapas, nonce de
  10 s) e o runner nativo `opencode run` (sem `--auto`/`--yolo`, contexto de tela opt-in,
  integração automática do MCP local via `OPENCODE_CONFIG_CONTENT` e `ProcessTreeGuard`).

### `mda-platform` — portabilidade
Traits para:
- `ScreenCapture` (WGC + D3D11/WIC no Windows; ScreenCaptureKit no macOS; portal/PipeWire ou X11 no Linux)
- `InputDriver` (SendInput no Windows; CGEvent no macOS; XTest/portais no Linux)
- `Accessibility` (UIA no Windows; AX no macOS; AT-SPI no Linux)
- `AudioCapture` / `Transcription` (WASAPI implementado por `WasapiCapture` em `mda-win`; CoreAudio/PulseAudio e transcrição local no futuro)
- `Overlay` (janela transparente Tauri/WebView2; WKWebView/WebKitGTK no futuro)
- `SecretStore` (Credential Manager/DPAPI; Keychain; libsecret)
- `InputMonitor` (hooks de teclado/mouse para `Esc` duas vezes e takeover)

### `mda-win` — captura e execução aprovada
- Captura: WGC + D3D11 com fallback GDI, JPEG em memória, change gate e frame ring
  (detalhes na implementação e nos testes do crate). `LatencyWindow`/`LatencySummary`
  (janela limitada, capacidade 64 no loop) alimentam `StreamStats.recent_capture_ms`,
  `recent_encode_ms`, `recent_tick_ms` e `recent_emit_interval_ms` (com `serde(default)`
  para compatibilidade). Fixtures determinísticos em `crates/mda-win/tests/pipeline_fixture.rs`
  cobrem change gate (primeiro/mudou/inalterado/heartbeat em várias resoluções), JPEG
  limitado/determinístico, frame ring e estatísticas/evicção de latência com frames BGRA
  sintéticos; captura real/WGC/GDI continua sem automação e exige desktop real.
- `input.rs`: `ExternalTarget` (handle, PID, título e retângulo da janela) e
  `external_foreground_target()`, que ignora o próprio app, janelas invisíveis/sem título
  e as classes shell (`Progman`, `WorkerW`, `Shell_TrayWnd`). `same_window` exige handle,
  PID e bounds iguais (janela movida/redimensionada invalida o plano).
- `execute_action(action, target, monitor)`: valida ação/campos/teclas **antes** de
  qualquer injeção; converte coordenadas normalizadas 0..1000 usando origem/tamanho do
  monitor; suporta Click, DoubleClick, RightClick, Move, Type (Unicode UTF-16), Key,
  Hotkey (teclas nomeadas, F1–F24, letras/dígitos com Shift para maiúsculas/pontuação,
  modificadores ctrl/shift/alt/win com limpeza), Scroll (roda; negativo = baixo) e Wait
  (0–5000 ms em fatias). `Done`/`Ask`/desconhecidos são rejeitados antes de ativar.
- Execução: restaura se minimizada, chama `SetForegroundWindow` com retries (até 800 ms)
  e exige `GetForegroundWindow` igual ao HWND alvo; revalida o foco entre fases, blocos
  de digitação e espera; cliques/scroll verificam `WindowFromPoint(x, y)` (ancestral raiz
  igual ao alvo) antes de injetar. O posicionamento do cursor usa `SendInput` com
  `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` (não `SetCursorPos`),
  para que os movimentos o app gere carreguem o flag de injetado e sejam ignorados pelo hook
  de takeover. O takeover é limpo uma vez antes de `activate_target` (nunca depois da
  ativação nem dentro do loop de ações), então input físico durante a janela de retry de
  ativação (até ~800 ms) ainda aborta; `Esc` duas vezes em até 600 ms (poll por
  `GetAsyncKeyState`), teclado/mouse físicos (flag de takeover), troca de foco ou perda do
  alvo abortam e soltam modificadores. `execute_action_sequence` usa o mesmo caminho
  (limpa antes da ativação e checa abort entre ações; usado pelo perfil OCM type+Enter).
- Testes são puros (mapeamento de ponto, parsing de teclas/atalhos, rejeição de alvo/ação
  inválidos antes da injeção, observação de foreground nunca retorna o próprio processo);
  a injeção real via SendInput não é exercitada por testes automatizados.
- `uia.rs` — **UI Automation (modo Background)**:
  - `snapshot_target(target, max_depth, max_nodes)`: BFS limitado (profundidade 1–6, até
    200 nós; o Tauri passa 4/80; nomes/ids truncados em 120/80 chars) na árvore ControlView
    do alvo; nunca lê `ValuePattern.CurrentValue`; campos de senha só expõem
    `isPassword = true` sem nome/id. Cacheado em memória por alvo/plano e invalidado quando
    o alvo ou o plano muda.
  - `execute_action_background(action, target, monitor)`: não chama `SendInput`,
    `SetCursorPos` nem `SetForegroundWindow`. Revalida handle + PID + bounds antes das
    chamadas de padrão e rejeita DoubleClick/Type/Key/Hotkey/Move/Done/Ask antes do COM
    (use Drive; DoubleClick não tem padrão UIA fiel). Suporta Click (Invoke → Toggle →
    SelectionItem → ExpandCollapse), RightClick (ExpandCollapse quando recolhido), Scroll
    (ScrollPattern vertical: ~5% por passo, clamp 0-100, com fallback de incremento) e Wait
    (0-5000 ms em fatias de 25 ms) interrompível por `Esc` 2×. Área em branco não cai no
    elemento raiz/janela; o ponto precisa estar dentro dos bounds do alvo e o fallback para
    ancestrais só sobe enquanto cada um passa nas mesmas checagens. Elementos de senha,
    desabilitados, fora da tela/ocultos ou de outro processo são rejeitados (inclusive como
    candidatos de scroll). Testes puros cobrem limites, mapeamento de control
    types/padrões, escolha do menor elemento contendo o ponto e rejeição de alvo/ação
    antes do COM; ações Background reais ainda precisam de
    verificação manual em apps reais.
- `audio.rs`: `WasapiCapture` implementa `mda-platform::AudioCapture` com captura WASAPI em
  modo compartilhado no endpoint padrão de entrada (`eCapture`/`eConsole`), inicialização e
  desinicialização de COM (`CoInitializeEx`/`CoUninitialize`, tolerando modo já alterado),
  suporte a float32/PCM16 e `WAVE_FORMAT_EXTENSIBLE` (`resolve_input_format`), validação do
  mix format (`resolve_mix_format` checa `nBlockAlign`/`nAvgBytesPerSec` e o comprimento de
  bytes do pacote é checado antes do slice), downmix para mono e `StreamingResampler`
  com fase fracionária e histórico de filtro preservados entre pacotes (low-pass causal de
  3 taps `0.25, 0.5, 0.25` ao fazer downsampling) para 16 kHz mono `i16`; helpers puros
  `rms_level` (0–100) e `encode_wav_pcm16` (RIFF/WAVE de 44 bytes). Fora do Windows é um stub
  `Unsupported`. Os testes são puros (nenhum microfone real é gravado).
- `secret.rs`: `WindowsSecretStore` implementa `mda-platform::SecretStore` sobre o Windows
  Credential Manager para `MultiDiveAI/DeepSeekApiKey` e `MultiDiveAI/SttApiKey`
  (`SecretKind::SttApiKey`). `validate_api_key`/`validate_stt_api_key` aparam e limitam a
  chave (8–512 chars, sem espaços/controle); valores nunca são logados nem devolvidos ao
  frontend.
- `hooks.rs`: instala hooks `WH_KEYBOARD_LL`/`WH_MOUSE_LL` apenas de observação numa thread
  própria com message loop; todo caminho chama `CallNextHookEx` e nunca suprime input,
  ignora `code < 0` e eventos injetados (incluindo `LLKHF_INJECTED`/`LLKHF_LOWER_IL_INJECTED`/
  `LLMHF_INJECTED`/`LLMHF_LOWER_IL_INJECTED`). `DoubleEscapeTracker` é puro (600 ms) e
  ignora auto-repeat do teclado enquanto `Esc` está pressionado (exige soltar e pressionar
  de novo); registro e teardown são serializados por mutex de registro. Cada registro tem
  id de dono/geração e um flag de liveness por registro (limpo quando a thread do hook
  encerra), então um guard obsoleto não limpa um registro mais novo nem posta `WM_QUIT` numa
  thread id morta/reutilizada; o teardown explícito dos guards de hooks e hotkey roda em
  `tauri::RunEvent::Exit`, e `hooks_ready` só é marcado se o guard foi realmente guardado
  (mutex envenenado falha fechado). Input físico marca o flag global de takeover (limpo
  antes da ativação no Drive e após validação no Background; os dois checam takeover nos
  caminhos de abort). O callback de `Esc` 2× é despachado num worker limitado (canal
  `try_send`), fora da thread do hook, com `catch_unwind`; falha de registro é não fatal e
  aparece em `AppInfo`/onboarding. O polling de `Esc` 2× e `Ctrl+Alt+Q` continuam. Testes
  automatizados são puros — hooks reais, `Esc` 2× e takeover ainda exigem validação manual
  no desktop Windows.
- `hotkey.rs`: registra `Ctrl+Alt+Q` via `RegisterHotKey` numa thread própria com message
  loop (`GetMessageW`); o handle desregistra ao ser solto. Falha de registro (atalho em uso
  ou fora do Windows) é retornada ao chamador e não derruba o app. O app Tauri usa esse
  callback, o ícone de bandeja (Mostrar/Parar plano-percepção/Sair) e o fechamento da janela
  principal para ocultar na bandeja; `trigger_global_stop` cancela o dry-run ativo, para a
  percepção, limpa o overlay, cancela captura/download/partial de voz e emite
  `app://global-stop` (sem injetar input).
- `process_tree.rs`: `ProcessTreeGuard` anexa o processo filho a um Job Object do Windows
  com `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; `terminate()` chama `TerminateJobObject` com
  fallback para o PID direto e `Drop` fecha o handle (matando descendentes restantes). É
  usado no npm install/probes de versão, no `opencode run` nativo e no
  `whisper-server.exe` local.
- `windows_list.rs`: listagem limitada de janelas visíveis para permissões do agente
  (`MAX_VISIBLE_WINDOWS = 64`, até 512 janelas escaneadas, títulos sanitizados/truncados em
  200 chars, id estável `win:<pid>:<hwnd-hex>`), com processos de navegador detectados
  (janelas/abas pelo título da aba ativa) e ordenação determinística. Regras puras testadas;
  captura real de janelas é manual.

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
2. Screenshot é **opt-in** (switch desligado por padrão). Quando ligado, o app oculta a
   própria janela principal e o HUD flutuante durante uma captura nova (um guard RAII
   restaura mostrar+foco e ressincroniza o HUD sem focá-lo em sucesso, erro, cancelamento
   ou drop) e usa esse frame JPEG só em memória. Não existe cache de frames: a percepção
   guarda apenas o último evento para a UI (limpo ao parar) e nunca há reaproveitamento de
   frame antigo.
3. Prompt + histórico + objetivo (+ JPEG) seguem para `POST /chat/completions` com
   streaming SSE pelo `DeepSeekAsyncClient` (`thinking` desligado, deadline de 60 s,
   limites de 2 MiB/1 MiB, erros sanitizados). A chave vem de `DEEPSEEK_API_KEY` (prioridade)
   ou, se ausente, do Windows Credential Manager via `resolve_deepseek_config`.
   Cancelamentos são checados antes da captura, durante/após a captura e antes do envio;
   cancelar antes do envio retorna um `PlanOutcome` cancelado sem upload.
4. A tarefa de rede roda no runtime async e envia os chunks por um canal `mpsc` para o
   worker de sessão (`run_dry_run_messages`, em thread bloqueante). O `ActionStreamParser`
   processa o stream de forma incremental e cada ação é classificada pelo `SafetyGate` em
   modo dry-run (`preview_only=false` só para manter a classificação informativa; nenhuma
   ação é executada).
5. Cada passo vira um evento `plan://step` para a lista na UI, identificado por `planId`
   e `clientToken` (token por execução gerado no frontend, ou fallback aleatório não secreto
   `plan-<hex>` do backend quando omitido; a UI filtra eventos pelo token e
   deduplica por sequência); ao final o comando retorna `PlanOutcome` (passos, narrativa
   truncada em 4000 chars, motivo de término, flags de truncado/cancelado). Um `Done`/`Ask`
   final ou parada de callback liga `session_stop`, descartando a resposta de rede em
   ~25 ms; `run_dry_run_plan` é single-flight (o guard só é liberado quando o worker de
   sessão termina) e `cancel_dry_run` interrompe o plano ativo.
6. Nenhum input é injetado no desktop durante o plano e frames não são logados nem
   persistidos (não há cache de frames).
7. **Ciclo de replanejamento:** `run_dry_run_plan(..., continueCycle=true)` exige o mesmo
   objetivo do plano armazenado, screenshot opt-in novo e ao menos um passo já executado;
   o histórico (até 24 passos executados, resumidos/truncados) é inserido antes do pedido
   atual para o modelo continuar sem repetir ações. O plano anterior ainda é validado e
   substituído; cada novo passo continua exigindo aprovação explícita.

### Fluxo de execução aprovada (fase 2, parcial)

1. Um plano concluído e não cancelado é guardado só em memória (`StoredPlan`: id, token,
   objetivo, passos, alvo aprovado, `PlanMonitor`). O `PlanMonitor` é escolhido pelo centro
   do alvo (maior interseção/primário como fallback), a captura opt-in usa esse monitor e
   coordenadas/overlay/execução exigem id+geometria exatos (senão é preciso novo plano).
   Um novo plano limpa o anterior; geração de plano e execução são serializadas por
   `ExecutionState.phase` (idle/planning/executing, com guard RAII). Apps excluídos, o
   toggle de replanejamento automático, `onboardingCompleted`, `permissions` (tela/alvos
   permitidos) e `voice` (modo/modelo offline/parcial) são persistidos em
   `%APPDATA%\MultiDiveAI\settings.json` (modo privado não é persistido; JSON legado sem a
   chave assume `false`). No modo contínuo, após um passo aprovado ser executado,
   o frontend agenda `run_dry_run_plan(continueCycle=true)` com o mesmo objetivo e frame novo.
2. `execute_plan_step(planId, sequence, clientToken, confirmRisk, confirmationToken)` só
   aceita modo **Background** ou **Drive** (nunca Preview/Guide), token não vazio e fase
   idle. Valida id do plano/token, passo existente e não executado, não
   `Blocked`/`Done`/`Ask`, reavalia a ação com o `SafetyGate` atual e exige que o alvo salvo
   (handle + PID + bounds) ainda seja o alvo externo atual; senão é preciso gerar um novo
   plano. O monitor armazenado no plano é usado (e restrito pela tela permitida, quando
   definida). `set_execution_mode` alterna
   Preview/Guide/Background/Drive sob lock e é recusado durante execução;
   `set_preview_mode` permanece como alias Preview/Drive; Preview e Guide mantêm
   `SafetyGate.preview_only=true`.
3. Bloqueado nunca executa. `Allow` executa no clique explícito em **Executar**.
   Sensível/destrutivo retorna `needs_confirmation` com um nonce de uso único de 128 bits
   (OS-random) emitido pelo backend (validade 5 s, um por plano, ligado a sequência+nonce;
   tentativa falha invalida o nonce); o segundo clique envia `confirmRisk=true` + nonce
   válido e consome o nonce. `confirmRisk=true` isolado é rejeitado — a confirmação em duas
   etapas é garantida no backend, não só na UI.
4. A execução roda em thread bloqueante: em **Drive** chama `execute_action` (SendInput);
   em **Background** chama `execute_action_background` (padrões UIA, sem mover o mouse ou
   injetar teclado; passos de teclado/movimento são desabilitados na UI e rejeitados no
   backend). O passo marcado como executado não roda de novo e o resultado retorna
   `ExecuteOutcome` (`executed`|`needs_confirmation`, mensagem, duração, título do alvo,
   eventos de input, token). Erros do executor viram mensagens na UI.
5. Em Drive, teclado/mouse físicos, `Esc` duas vezes (600 ms) ou troca de foco interrompem
   e liberam modificadores; em Background, teclado/mouse físicos ou `Esc` 2× interrompem
   cliques/scroll/espera e o alvo é revalidado por handle/PID/bounds. Um passo executado durante o qual o plano mudou retorna erro pedindo
   novo plano. A barra de execução da UI mostra dicas por modo e a barra lateral indica
   Preview/Guide/Background/Drive ativo. O cartão "Árvore acessível do alvo" chama
   `get_uia_snapshot(refresh?)` sob demanda (snapshot cacheado em memória e invalidado
   quando o alvo/plano muda; nada de valores ou frames é logado).
6. Em **Guide**, `show_guide_step(planId, sequence, clientToken)` valida modo, fase e
   token, converte o passo numa anotação normalizada (anel/ripple no ponto aprovado ou nota
   textual no centro do alvo), exige que o alvo atual ainda seja a mesma janela aprovada no
   plano (handle + PID + bounds; senão pede novo plano), posiciona o overlay no monitor
   armazenado no plano (mesmo espaço normalizado do planner/screenshot, restrito pela tela
   permitida quando definida) e mostra a janela `overlay`
   click-through (`set_ignore_cursor_events`, não-focável), emitindo
   `overlay://annotations`. `src/overlay.ts` desenha anel, ripple ou nota sem capturar tela;
   nada é injetado nem executado. `hide_overlay`, troca de modo (que também limpa
   confirmações pendentes), novo plano, mudança/fechamento do alvo ou parada limpam o
   overlay.

### Interface final (tema claro padrão), Configuração, permissões e HUD flutuante

1. **Janela principal final (tela única sem scroll) com tema claro padrão:** o tema claro é
   o padrão (`<html data-theme="light">`; tokens em `:root`: fundo `#f4f7fb`, superfície
   `#ffffff`, borda `#dce5f0`, texto `#0f1b2d`, discreto `#5c6e86`), com o tema escuro como
   override `html[data-theme="dark"]` preservando a paleta azul-escura premium (fundo
   `#080E1B`, sidebar `#0B1424`, superfície `#111C30`, borda `#243651`, primária `#0878F9`,
   ciano `#34D9E8`, sucesso `#16C784`, aviso `#F5B942`, perigo `#F05D67`, texto `#F1F5FC`,
   discreto `#91A1B8`). `#theme-toggle-btn` alterna claro/escuro, atualiza
   `aria-pressed`/`aria-label` e persiste apenas `localStorage["multidive.theme"]`
   (`"dark"` seleciona escuro, qualquer outro valor = claro; preferência só de UI). O layout
   final é de **tela única sem scroll** em 1280×720, 1366×768, 1600×900 e 1920×1080/DPI
   (overflow da página oculto; apenas o corpo do modal de configurações e blocos de saída
   rolam internamente). A sidebar de 220px (recolhível para 68px por
   `#sidebar-collapse-btn`/`.shell.sidebar-collapsed`, `aria-expanded`/`aria-label`,
   `localStorage["multidive.sidebarCollapsed"]`, marca e rodapé/pílula de preview mantidos,
   oculta em ≤900px) tem um único botão de menu **Configuração** `#settings-btn` (o link do
   onboarding também abre a Configuração). O modal `#settings-backdrop`/`#settings-card` é
   `role="dialog"`, `aria-modal`, fecha com Esc, prende Tab dentro do diálogo, marca o fundo
   como `inert`, restaura o foco e tem corpo com scroll interno; contém DeepSeek (uma única
   linha de modelo "DeepSeek V4.1 Flash 1214", estado/gerenciador da chave e Configuração ›
   Voz / STT), Privacidade & Exclusões e **Permissões do agente** `#permissions`, além de
   `<details>` avançado com UIA (`#uia-section`). O modelo aparece uma vez no chip superior
   ("DeepSeek"/status da chave) e uma vez na Configuração. O cartão **Visão do agente**
   (`#capture`) foi simplificado: botão único `#live-btn` ("Iniciar Dive AI"/"Parar Dive
   AI") + aviso persistente `#vision-warning` "O agente está vendo sua tela agora"; todos os
   metadados técnicos/prévia (WGC/D3D11, GDI, fps, backend, monitor, resolução, seq/reason,
   tempos, emitidos/pulados, diff, bytes JPEG) foram removidos do DOM. O cartão Segurança
   tem texto amigável (Segurança / Você está no controle / Protegido, mesmo switch de
   Preview) e os chips de teste rápido de política foram removidos. `get_app_info` continua
   devolvendo `features` (API inalterada) e o status da feature `voice` é `"ready"` no
   Windows (`"partial"` fora do Windows). IDs/handlers/IPC existentes preservados (incluindo
   `#prompt-count`, `#plan-empty-cta` e os IDs de tema/sidebar/voz: `#voice-btn`,
   `#voice-panel`, `#voice-status-text`, `#voice-level`, `#voice-level-fill`,
   `#voice-timer`, `#voice-stop-btn`, `#voice-transcript`, `<details class="stt-config">`
   com `#stt-provider-label`/`#stt-key-state`/`#stt-key-input`/`#stt-save-btn`/
   `#stt-clear-btn`/`#stt-output`), mais os novos `settings-*`, `permissions/*` e
   `voice-mode-select`/`voice-partial-toggle`/`voice-offline-section`/`voice-offline-model`/
   `voice-model-status`/`voice-model-download-btn`/`voice-model-progress`.
2. **Permissões do agente (`list_agent_targets`/`set_agent_permissions`):** comandos
   `ensure_main_webview`; `list_agent_targets` recusa modo privado e devolve monitores
   limitados, janelas visíveis/apps abertos (incluindo janelas/abas de navegador pelo título
   da aba ativa, `windows_list.rs`) e as permissões atuais. `set_agent_permissions` valida/
   normaliza (processo/título sem distinção de caixa; máximo 32 alvos, título ≤200 chars,
   monitor ≤120 chars), persiste em `settings.json` (`permissions`) e, se mudou, limpa
   alvo/caches/overlay. Quando `allowed_targets` não é vazio, planejamento, execução, MCP
   `observe`/`screenshot`, UIA, prévia de captura, percepção contínua, perfil OCM e contexto
   de tela nativo só aceitam alvos permitidos (processo ou processo+título); `allowed_monitor`
   (ids estáveis de dispositivo) restringe monitores/telas (`apply_allowed_monitor`,
   `permissions_allow_monitor`). Modo privado e apps excluídos são checados primeiro e
   sempre têm prioridade. Falha sem alvo verificável é fail-closed.
3. **Janela `hud`:** `hud.html` + `src/hud.ts` + `src/hud.css` (entrada múltipla do Vite,
   gerando `dist/hud.html`), configurada em `src-tauri/tauri.conf.json` com 480×88,
   transparente, `decorations=false`, always-on-top, `skipTaskbar`, `visible=false` e
   `focus=false`. Fica oculta em idle e é não-focável (`set_focusable(false)`, nunca
   `set_focus`); o backend a posiciona no canto superior direito do monitor primário com
   margem de 24px (`hud_top_right_position`/`sync_hud_window`). A capability `default`
   inclui `hud` apenas com `core:default`; o CSP não mudou.
4. **Estado derivado, sem segundo motor:** `current_hud_state`/`derive_hud_state`
   calculam o `HudState` camelCase (`status`, `title`, `detail`, `goal`, `planId`,
   `totalSteps`, `completedSteps`, `currentStep`, `progressPercent`, `pauseSupported`,
   `mode`, `privateMode`, `updatedAtMs`) a partir de `AppState`/`last_plan`/fase e de
   overrides transitórios; não há polling nem captura nova. `emit_hud_state` envia
   `hud://state` com `emit_to("hud", ...)` (fallback `emit` global) nas transições reais
   (`planning`, `executing`, `awaiting_approval`, `completed`, `error`, `stopped`,
   `idle`, modo privado, troca de modo, parada global, cancelamento). `get_hud_state` é
   somente leitura; `hud_stop` e `hud_show_main` aceitam apenas webviews `hud`/`main`
   (`ensure_hud_or_main_webview`): o primeiro reutiliza `trigger_global_stop` (que já
   emite o estado atualizado), o segundo mostra/foca a janela principal
   (`show_main_window`).
5. **Regras de segurança/UX do HUD:** o HUD nunca confirma ações sensíveis/destrutivas
   (cada passo continua exigindo aprovação explícita na UI) e não carrega nonces,
   `clientToken` nem segredos; textos passam por `redact_sensitive` e são truncados
   (≤140 no detalhe, ≤120 no objetivo). O progresso usa apenas etapas executáveis
   (`completed_executable`/`total_executable`, excluindo `Blocked`/`Done`/`Ask`:
   `Some(100)` quando todas terminam, `None` quando não há nenhuma), enquanto
   `totalSteps`/`completedSteps` mantêm as contagens reais do plano. `pauseSupported` é
   sempre `false` (Pausar aparece desabilitado, sem backend de pausa); Parar usa a parada
   global e Expandir abre a janela principal. Durante `executing` o HUD fica click-through
   (`set_ignore_cursor_events(true)`) para que cliques do Drive passem ao alvo, voltando a
   ser interativo em `planning`/`awaiting_approval`/`completed`/`error`/`stopped`;
   alternativas de parada continuam `Ctrl+Alt+Q`, bandeja e janela principal. Em modo
   privado o HUD fica oculto (estado vira `idle` com `privateMode=true`, sem objetivo ou
   plano) e overrides são descartados; trocar de modo limpa o override de confirmação
   pendente; parada global em idle não abre o HUD. O frontend `hud.ts` usa apenas
   `textContent`, descarta estados fora de ordem por `updatedAtMs` e só exibe a prévia de
   demonstração fora do Tauri.
6. **Captura opt-in sem HUD:** `WindowRevealGuard::hide` oculta `main` e `hud`, marca
   `hud_capture_suppressed` e serializa supressão/visibilidade com o mutex folha
   `hud_window_sync` (sem segurar locks durante emits ou getters de janela que bloqueiam na
   thread principal); `reveal`/`Drop` restauram a janela principal e ressincronizam o HUD
   sem focá-lo. Assim o HUD nunca aparece nos frames enviados ao DeepSeek. Limitações
   conhecidas (LOW): o HUD não-focável deixa os botões apenas para mouse (teclado usa
   janela principal/bandeja/atalho); estados terminais ficam visíveis até o próximo
   plano/parada/modo privado; nem todo comando legado valida o label da webview
   (pré-existente); visibilidade, click-through, transparência e interação reais com o
   Drive exigem validação manual no Windows.

### Onboarding, automação OCM e MCP (fase 2/4)

1. **Onboarding:** `get_onboarding_status` (somente janela `main`) retorna modo de
   execução, presença/origem da chave DeepSeek, atalho global, status dos hooks
   (`hooksReady`/`hooksDetail`) e `completed`; `set_onboarding_completed` (somente janela
   `main`) persiste a flag. A UI
   mostra um diálogo na primeira execução (`role="dialog"`, `aria-modal`) com checklist e
   link para privacidade/exclusões; **Concluir configuração** persiste no backend,
   **Agora não**/`Escape` dispensam só na sessão; reabrir a chave/modo atualiza o checklist.
   Não é um prompt de permissão do SO — no Windows este build não precisa de prompt separado
   de captura/acessibilidade.
2. **Perfil OCM:** `run_ocm_window_profile` (janela `main`) aceita só `orchestrate`/`plan`
   (mais tarefa opcional, sem caracteres de controle/bidi/formatação), monta o comando slash
   e só digita no modo **Drive** na última janela externa em foco. `type` e `Enter` passam
   por `SafetyGate` fresco; veredito `Blocked` nunca roda; sensível/destrutivo retorna
   `needs_confirmation` com nonce de uso único de 5 s emitido pelo backend e vinculado ao
   comando, perfil e snapshot exato do alvo (tentativa inválida/expirada falha). O pending é
   limpo em troca de modo, modo privado ou parada global; o takeover é checado entre digitar
   e pressionar Enter; a lista de apps excluídos é checada antes de
   `evaluate_profile_confirmation` (alvo excluído falha fechado antes de qualquer nonce de
   confirmação) e rechecada imediatamente antes de digitar
   (`ensure_ocm_target_not_excluded`).
3. **Abrir projeto:** `launch_ocm_project` (janela `main`) valida diretório absoluto local
   (rejeita UNC/dispositivo/controle), remove o prefixo verbatim `\\?\C:\...` -> `C:\...`,
   rejeita `\\?\UNC\...`/`\\?\Volume{...}` e revalida o caminho canônico local não-UNC,
   recusa modo privado e inicia `MDA_OPENCODE_BIN` ou `opencode` direto, sem shell, sem
   argumentos, com o diretório como `current_dir`; o runner é injetável para testes puros
   (nenhum processo real é iniciado nos testes).
4. **Servidor MCP:** `start_mcp_server`/`stop_mcp_server`/`get_mcp_server_status` (somente
   janela `main`); start é idempotente, gera token hex de 32 bytes aleatórios só em memória,
   escolhe porta efêmera em `127.0.0.1` e para o servidor no stop/drop. O status expõe
   `running`/`port`/`url`/`tokenConfigured`, nunca o token. `act` do MCP chama o mesmo
   `execute_plan_step` sem campos de confirmação, recusa planos gerados via MCP `run_goal`
   (`PlanOrigin::Mcp`; a UI não carrega planos de origem MCP, então executar via MCP exige
   gerar o plano na UI do MultiDive AI e portar o `clientToken` emitido pela UI), remove
   `confirmationToken` da resposta e, em `needs_confirmation`, só descarta o nonce pendente do plano quando
   plano/sequência/nonce coincidem; `run_goal` só planeja em dry-run e devolve `clientToken`
   de correlação não secreto (fallback aleatório falha fechado se o RNG falhar); `screenshot`
   respeita modo privado e fica só em memória; `observe`/`status` não expõem segredos/tokens.
   Resultados com nonce (`ExecuteOutcome`, `StepDecision`, `OcmCommandOutcome`) redigem o
   token no `Debug`.
5. **Preset OCM:** `get_ocm_mcp_preset` (janela `main`) exige servidor ativo e devolve o
   JSON de configuração remota para o servidor `multidive` com
   `Authorization: Bearer <token>` e uma versão estruturalmente redigida; a UI mostra a
   versão redigida por padrão e só exibe o config completo ao clicar em **Revelar preset
   completo (contém token)** com aviso de que o token é secreto; o JSON completo fica só
   numa variável JS e é limpo/ocultado em erro ou quando o servidor para; nunca loga nem
   armazena o token.
6. **Runtime, autoatendimento e runner nativo:** o cartão unificado `#ocm` ("OCM · OpenCode")
   agrupa tudo; `#ocm-advanced` mantém MCP/Drive/CLI OCM/lançador em `<details>` recolhido.
   `get_opencode_runtime_status` (janela `main`) sonda versões de npm/opencode/ocm com
   limite de tempo e devolve detalhe amigável (npm ausente, etc.); `check_ocm` também tem
   detalhe amigável quando falta. `install_opencode_runtime` (`#ocm-install-btn`, janela
   `main`, bloqueado em modo privado) exige nonce backend de uso único (10 s, token
   desarmado em modo privado/parada global) e executa exatamente
   `npm install -g @opencode/cli@2.5.1 opencode-master@0.12.0` sem shell, com versões
   fixadas, timeout de 5 min, execução única, cancelamento em parada global/modo privado,
   saída limitada/redigida (256 KiB captura / 12.000 chars), resolução de npm
   env/PATH/prefixo e invalidação de cache. `run_opencode_native` (janela `main`) rejeita
   modo privado, valida pasta/perfil/tarefa e roda `opencode run <prompt>` (sem
   `--auto`/`--yolo`), com contexto de tela opt-in (padrão DESLIGADO; resumo limitado/
   redigido ≤1200 chars, omitido em modo privado/app excluído); inicia o MCP local em
   loopback (`ensure_mcp_server_running`) e injeta o config mesclado com
   `OPENCODE_CONFIG_CONTENT` existente (`mcp.multidive`), mantendo o bearer token só no
   ambiente do processo filho (nunca argv/logs/saída), fail-open se o MCP falhar e
   auto-parada do MCP se iniciado por essa execução via guard RAII; rechecagem de modo
   privado antes de registrar/iniciar; single-flight/cancel/parada global/privado/saída;
   timeout de 120 s; árvore de processos encerrada por `ProcessTreeGuard` (Job Object);
   saída limitada/redigida. Enter na pasta do projeto abre o projeto; a tarefa roda só pelo
   botão explícito **Executar no OpenCode**.

### Voz: WASAPI + STT em nuvem/offline e parcial (fase 3 parcial)

1. **Captura de áudio:** `crates/mda-win/src/audio.rs` (`WasapiCapture`, captura WASAPI em
   modo compartilhado no endpoint padrão `eCapture`/`eConsole`, 16 kHz mono PCM16,
   resampler streaming com fase/filtro preservados, `rms_level`, `encode_wav_pcm16`) é
   usado por uma thread única `mda-voice-capture` (single-flight, limite de 30 s). O VAD
   puro (`VoiceVad`) usa limiar de nível 12, fala mínima de 250 ms, silêncio final de
   1200 ms e timeout sem fala de 15 s; o worker emite `voice://level` (~60 ms) com
   `{ level, capturedMs }`. O áudio fica só em memória; amostras e WAV são zerados após o
   uso e não há gravação persistente. Fora do Windows `WasapiCapture` retorna
   `Unsupported`.
2. **Configuração (API e offline):** `VoiceSettings` persistido em `settings.json`
   (`mode:"api"|"offline"`, `offline_model:"base"|"small"|"turbo"`, `partial_enabled:false`
   por padrão; modo API preserva o comportamento de env/cofre). `get_voice_settings`,
   `set_voice_settings` e `download_voice_model` são `ensure_main_webview`; progresso
   `voice://model-progress` é só `main` e limitado a ~200 ms. Dados offline em
   `%LOCALAPPDATA%\MultiDiveAI\voice` (fallbacks) com `engine/` e `models/`. O zip oficial
   do whisper.cpp é baixado de URL HTTPS fixa, extraído com `tar.exe -xf` do Windows (sem
   shell, System32/PATH, zip apagado após extrair, `Release/whisper-server.exe`), e os
   modelos GGML vêm do HuggingFace com tamanho exato (`ggml-base-q5_1.bin` 59.707.625 B,
   `ggml-small-q5_1.bin` 190.085.487 B, `ggml-large-v3-turbo-q5_0.bin` 574.041.195 B),
   `.part` + rename atômico, execução única e cancelamento por parada global. O motor local
   roda `whisper-server.exe -m modelo --host 127.0.0.1 --port <efêmera> -l pt -nt -t <=4`
   em loopback (single-flight, pronto em até 20 s, stdout drenado/stderr limitado,
   `ProcessTreeGuard`, cache por modelo, parado em troca de modo/modelo, modo privado,
   download e saída). A transcrição usa `transcribe_local_whisper` (multipart em memória
   para `http://127.0.0.1:<porta>/inference`, redirects desligados, timeouts/limites, ≤4000
   chars, buffers zerados; sem arquivos de áudio).
3. **STT em nuvem:** `resolve_voice_stt_config` usa `SttConfig` (`mda-provider::stt`)
   com provider `openai` (padrão) ou `elevenlabs` (`MDA_STT_PROVIDER`, overrides
   `STT_API_URL`/`STT_MODEL`) e chave por precedência `STT_API_KEY` →
   `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → Windows Credential Manager
   `MultiDiveAI/SttApiKey`. A chave é validada (8–512 chars, sem espaços/controle), nunca
   ecoada/logada e redigida em `Debug`; o upload multipart segue HTTPS remoto/HTTP só
   loopback, sem userinfo/query/fragmento, sem redirects, timeout de 10 s de conexão/30 s
   total, limites de 4 MiB/512 KiB/4 KiB, erros sanitizados e transcript vazio rejeitado/
   limitado a 4000 chars. Offline: `VoiceStatus` usa `sttProvider:"offline"`,
   `sttSource:"local"`, `sttConfigured` = engine+modelo prontos e erros claros quando falta
   modelo/engine, sem fingir escuta.
4. **Comandos e eventos:** `get_voice_status`, `save_stt_api_key`, `clear_stt_api_key`,
   `start_voice_capture`, `stop_voice_capture`, `get_voice_settings`, `set_voice_settings`
   e `download_voice_model` são todos `ensure_main_webview` e devolvem `VoiceStatus`
   camelCase (`status/detail/sttConfigured/sttProvider/sttSource/capturing/lastTranscript/
   maxDurationMs/error`); `voice://state`, `voice://level`, `voice://transcript`
   (`{text,isFinal,error}`) e `voice://model-progress` são emitidos apenas para `main` com
   `emit_to` (sem broadcast global). `stop_voice_capture` é parada suave (transcreve o
   áudio coletado); parada global e modo privado fazem hard cancel (param o microfone,
   limpam estado e suprimem o transcript). `start_voice_capture` garante o engine offline
   em `spawn_blocking` e recheca privacidade/exclusão/configuração. A transcrição parcial
   opt-in (`partialEnabled`, intervalo ~900 ms, ≥700 ms de amostras novas, snapshot de 15 s/
   240k amostras, worker único latest-wins, cancel/privacidade/ownership, buffers zerados)
   emite `voice://transcript {isFinal:false}` só para texto não vazio e diferente, ignora
   erros, nunca muda status nem dispara plano.
5. **Privacidade e cancelamento:** modo privado bloqueia o início, limpa o último
   transcript, para o engine offline e cancela; app excluído em primeiro plano é rechecado
   a cada ~500 ms durante a captura e cancela/descarta sem transcrever; o worker checa
   cancel/privacidade antes e depois de iniciar o microfone; um novo início limpa
   `lastTranscript`. No encerramento (`RunEvent::Exit`),
   `shutdown_voice_capture`/`take_voice_capture_for_shutdown` juntam um worker em escuta,
   mas destacam um worker em `processing` (`shutdown_should_join`), cujo resultado tardio é
   descartado; um guard de drop limpa a posse em caso de panic. O engine offline é parado em
   troca de modo/modelo, modo privado, download e saída. Um request STT em andamento não
   pode ser interrompido no cancelamento/saída — o worker é destacado e o resultado é
   ignorado.
6. **UI e fluxo:** `#voice-btn` alterna a captura; o painel compacto `#voice-panel` mostra
   status, medidor de nível real, timer `capturedMs/maxDurationMs`, parar e transcript; a
   configuração de Voz / STT fica em **Configuração › Voz / STT** (seletor API/offline,
   toggle de transcrição parcial, modelo offline/tamanho/status/download/progresso e
   gerenciador de chave do provedor API). O frontend ignora eventos/transcript em modo
   privado, limpa transcript/UI no modo privado, oculta `lastTranscript` antigo durante
   escuta/processamento, mostra o detalhe/dica do backend para modo privado/STT ausente e
   desabilita o microfone em modo privado; o mock de navegador nunca finge estar ouvindo,
   configurado ou baixando; tudo usa `textContent`. O transcript final (`isFinal:true`)
   preenche o campo do prompt e aciona o fluxo dry-run existente (`runPlan()`) apenas
   quando não está em modo privado nem ocupado; planejar nunca executa e cada passo
   continua exigindo aprovação na UI.
7. **Validação:** testes automatizados são puros (helpers de áudio, URL/chave/multipart/
   parser/erros do STT com servidores TCP mock locais, download URL/tamanho/.part/percentual,
   args do whisper, worker parcial, VAD/estado/redação/desligamento no Tauri; nenhum
   microfone real, provider real, download real ou engine real é chamado). Captura real de
   microfone WASAPI, upload/transcrição em provider STT real, download/transcrição offline
   reais, alternâncias de privacidade/exclusão durante escuta/processamento e saída durante
   transcrição ainda exigem validação manual no desktop Windows.

## Segurança e privacidade

- OCM mutante exige confirmação humana em duas etapas na UI principal (nonce de uso único
  de 10 s vinculado aos argumentos; `run_ocm_command` só aceita chamadas da janela `main`;
  a confirmação é uma barreira de UX/consentimento, não um sandbox de OS contra código
  local malicioso), saída sempre redigida, `secrets reveal`/`--value` sempre negados.
- Servidor MCP local: só loopback, bearer token de sessão obrigatório (comparação em tempo
  constante; 401 antes de revelar rotas), sem CORS permissivo, `Cache-Control: no-store`,
  `X-Content-Type-Options: nosniff`, limites de 1 MiB de corpo e 8 KiB de headers, deadline
  de 5 s para leitura da conexão (headers/corpo; timeout de socket de 2 s), erro de parse
  tratado; token nunca é logado, ecoado ou devolvido pelo status. `dispatch_request` checa
  shutdown antes do handler e suprime a resposta se o shutdown ocorrer em voo; uma chamada
  de backend já despachada não é limitada pelo deadline de 5 s (limites próprios: 60 s do
  provider em `run_goal`, limites de ação na execução) e pode sobreviver ao
  `stop_mcp_server` até esse limite. O MCP não pode confirmar ações sensíveis/destrutivas
  (`act` recusa planos `PlanOrigin::Mcp`, remove o token e só limpa o nonce pendente quando
  plano/sequência/nonce coincidem; `confirm_risk`/`confirmation_token` são rejeitados no
  schema) — o modelo/agente externo nunca aprova a si mesmo.
- Perfil OCM e abertura de projeto: somente janela principal, bloqueados em modo privado;
  perfil só no Drive com `SafetyGate` fresco, nonce de 5 s vinculado a comando/perfil/alvo,
  checagem da lista de apps excluídos antes da confirmação (sem nonce para alvo excluído) e
  recheque antes de digitar, além de checagem de takeover entre digitar e Enter; lançamento sem shell, sem argumentos e com diretório local absoluto validado
  (prefixo verbatim removido; `\\?\UNC\...`/dispositivo rejeitados).
- Autoatendimento OCM e runner nativo: somente janela principal, bloqueados em modo
  privado; instalação com nonce backend de uso único (10 s), versões fixadas
  (`@opencode/cli@2.5.1`, `opencode-master@0.12.0`), sem shell, timeout de 5 min,
  single-flight, cancelamento em parada global/privado e saída limitada/redigida; token de
  instalação desarmado em modo privado/parada global. `opencode run` sem
  `--auto`/`--yolo`, contexto de tela opt-in (padrão desligado, omitido em modo
  privado/excluído), token MCP só em `OPENCODE_CONFIG_CONTENT` do processo filho (nunca em
  argv/logs/saída), MCP auto-iniciado/auto-parado, timeout de 120 s e árvore de processos
  encerrada por Job Object (`ProcessTreeGuard`).
- Permissões do agente: `permissions` em `settings.json` normalizado/limitado e aplicado no
  backend em planejamento, execução, MCP `observe`/`screenshot`, UIA, prévia de captura,
  percepção, perfil OCM e contexto nativo; `allowed_monitor` usa ids estáveis de
  dispositivo e `allowed_targets` casa processo ou processo+título; modo privado e apps
  excluídos sempre têm prioridade (fail-closed se não houver alvo verificável).
- Modelo de ameaças, fronteiras de confiança e riscos residuais: [`docs/THREAT-MODEL.md`](THREAT-MODEL.md).
- Modelo nunca pode aprovar a si mesmo; confirmação vem do usuário/UI.
- Bloqueio de `type` em campos de senha e comandos destrutivos; modos `Preview` e `Guide`
  não executam nada; `Background` usa apenas padrões UIA sem injeção de input (rejeitando
  DoubleClick e elementos offscreen/ocultos); `Guide` só desenha anotações num overlay
  click-through; `Drive` exige consentimento explícito para SendInput no alvo em primeiro
  plano.
- Execução aprovada é fail-closed: confirmação em duas etapas com nonce emitido pelo
  backend (5 s, uso único) para sensível/destrutivo, reavaliação fresca do `SafetyGate`,
  vínculo ao alvo em foco (handle + PID + bounds), `WindowFromPoint` em cliques/scroll no
  Drive, limpeza de modificadores e interrupção por `Esc` 2× em 600 ms, teclado/mouse
  físicos (takeover limpo antes da ativação do alvo) ou troca de foco.
  Background revalida handle/PID/bounds, rejeita campos de senha/desabilitados/outro
  processo e não ativa a janela. Snapshots UIA nunca leem valores nem nome/id de senhas.
  Bloqueados nunca rodam; o próprio app e a shell nunca são alvo.
- Chaves apenas em env ou cofre do SO; saída de CLI redigida; logs de auditoria sem segredos.
  A janela **Configuração** (seção DeepSeek) salva/remove a chave do DeepSeek no Windows
  Credential Manager (`save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status`),
  nunca devolve o valor à UI e mantém `DEEPSEEK_API_KEY` com prioridade quando definido. O
  bloco **Voz / STT** salva/remove a chave de voz no alvo `MultiDiveAI/SttApiKey`
  (`save_stt_api_key`/`clear_stt_api_key`), com precedência `STT_API_KEY` →
  `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → cofre, mesma validação (8–512 chars, sem
  espaços/controle) e nunca devolve o valor à UI; erros de voz são sanitizados (inclusive
  tokens GitHub).
- Voz: o áudio do microfone fica só em memória e é enviado ao provider STT configurado por
  HTTPS (ou loopback se `STT_API_URL` apontar para um gateway local) ou, no modo offline,
  ao `whisper-server.exe` em loopback, com buffers multipart/WAV zerados; o modo privado
  bloqueia o início, limpa o último transcript, para o engine e faz hard cancel, a parada
  global cancela sem transcrever (e cancela download/parcial), app excluído em primeiro
  plano é rechecado a cada ~500 ms e cancela/descarta sem transcrever, e o encerramento
  destaca um worker em transcrição (resultado descartado). Comandos de voz são restritos à
  janela `main` e eventos `voice://*` são entregues apenas a `main`; o transcript (até 4000
  chars) é exibido na UI/prompt e só segue ao DeepSeek quando um plano dry-run é gerado.
  Downloads offline usam só URLs HTTPS fixas/fixadas com validação de tamanho exato e
  `.part` atômico; a transcrição parcial (opt-in) é limitada (15 s/240k amostras), zerada e
  nunca dispara plano. Um STT em andamento não é interrompível no cancelamento/saída — seu
  resultado é ignorado. Download/engine reais ainda exigem validação manual.
- Controles globais: `Ctrl+Alt+Q` e a bandeja apenas cancelam plano, param a percepção e
  limpam o overlay; nenhum deles injeta input no desktop.
- Privacidade: o modo privado (`set_private_mode`) bloqueia planejamento, captura,
  percepção, snapshots UIA, overlay e execução, cancela o dry-run ativo, para a captura,
  limpa alvo/caches e descarta o último plano. Apps excluídos (`set_excluded_apps`) são
  normalizados como nomes de executável em minúsculas (sem caminho, até 64 itens/80 chars,
  deduplicados por stem) e o tracker ignora o alvo quando o processo em foco está na lista
  (limpando caches/overlay); o `ExternalTarget` agora expõe `process_name`.
- Pré-visualização: `preview_plan_step` usa o mesmo overlay click-through e o mesmo
  vínculo de plano/token/alvo que o Guide, mas a partir de qualquer modo; nunca executa nem
  injeta input e respeita modo privado/passos bloqueados/executados.
- HUD flutuante e sidebar: o HUD só projeta estado sanitizado (sem nonces, `clientToken`
  ou segredos), não confirma nada, fica oculto em modo privado e durante a captura opt-in
  do plano, é não-focável e fica click-through durante `executing`; `hud_stop`/`hud_show_main`
  validam o label da webview (`hud`/`main`), a capability `default` inclui `hud` só com
  `core:default` e o CSP não mudou. A preferência de sidebar recolhida vive apenas em
  `localStorage["multidive.sidebarCollapsed"]` (UI) e nunca controla permissões ou execução.
- Sem gravação persistente de tela ou áudio: frames e áudio de voz ficam apenas em
  memória, sem cache de frames e sem persistência de transcrição. O plano dry-run usa
  screenshot opt-in (padrão desligado, captura nova com a janela oculta), não mantém cache
  de frames e sanitiza/trunca erros do provider. A preferência de tema vive apenas em
  `localStorage["multidive.theme"]` (tema claro padrão; `"dark"` seleciona escuro) e a de
  sidebar em `localStorage["multidive.sidebarCollapsed"]`; nenhuma das duas é estado de
  segurança.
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
  e loop dry-run com transporte fake; `mda-safety` testa `set_preview_only` preservando
  termos sensíveis customizados.
- `mda-win::input` puro: mapeamento de ponto, parsing de teclas/atalhos, vínculo do alvo
  a handle/PID/bounds, rejeição de ação/alvo inválidos antes de injetar, observação de
  foreground sem o próprio processo (sem SendInput real).
- `mda-win::uia` puro: limites do snapshot, catálogo de control types/padrões, escolha do
  menor elemento contendo o ponto, direção/clamp do scroll, rejeição de ações não
  suportadas e validação de alvo antes do COM (sem acionar padrões reais). O exemplo
  `cargo run -p mda-win --example uia_probe` faz apenas leitura de um snapshot real; ações
  UIA ao vivo ainda precisam de verificação manual em apps reais.
- Tauri: testes de aprovação/execução (nonce de duas etapas, alvo, fases, plano alterado),
  modos Preview/Guide/Background/Drive, seleção de monitor/anotação do Guide, histórico do
  ciclo (`continueCycle` exige objetivo igual, frame novo e passo executado; limite de 24),
  OCM com aprovação, `set_preview_mode`, onboarding (persistência/`onboardingCompleted` e
  JSON legado), perfil OCM (nonce vinculado a comando/perfil/alvo, limpeza de pending,
  bloqueio por modo/privacidade, takeover), lançador de projeto (runner injetável, sem
  processo real) e servidor MCP (start idempotente, status sem token, `act` sem
  autoconfirmação e recusando planos `PlanOrigin::Mcp`, `run_goal` dry-run, match de
  pending por plano/sequência/nonce, `Debug` redigido de resultados com nonce, token de
  cliente fail-closed, preset redigido) e HUD (derivação pura de estados
  idle/planning/executing/awaiting/completed/error/stopped, privacidade, supressão de
  override por modo/privacidade, parada global em idle, progresso só por etapas
  executáveis, redação/limites de texto, serialização camelCase, posicionamento 24px e
  predicados de visibilidade/click-through), voz pura (VAD, throttle de nível/recheck de
  privacidade, sanitização de erros incl. GitHub, decisão de join/detach no shutdown, guard
  de panic, preflight privado/excluído/duplicado, status/config erro e contrato camelCase
  de `VoiceStatus`/eventos), permissões (normalização estrita/leniente, matching
  processo/título, seleção de monitor, gates de observação/captura e persistência),
  configuração offline (modelos/tamanhos/URLs, prontidão, args do whisper, worker parcial,
  throttle de progresso), runtime/instalação OCM (nonce de duas etapas/args fixados) e
  runner nativo (prompt/contexto de tela redigido/omitido, merge de
  `OPENCODE_CONFIG_CONTENT`, token só em env, guard de MCP auto-iniciado).
- `mda-win::audio`: helpers puros de WAV PCM16 (cabeçalho + amostras), RMS 0–100, downmix
  mono, resampler linear e streaming (fase/comprimento/continuidade entre pacotes),
  classificação/validação de mix format float32/PCM16/extensível e conversão de pacote a
  16 kHz; stub `Unsupported` fora do Windows (nenhum microfone real é capturado).
- `mda-provider::stt`: resolução de provider/chave/precedência/overrides, validação de chave
  sem eco, URL HTTPS/loopback, enquadramento multipart OpenAI/ElevenLabs/whisper.cpp local,
  parsing/limite de transcript e servidores TCP mock locais para ambos os providers e para
  `/inference`, erros sanitizados sem eco da chave e limite de resposta de 512 KiB (sem
  chamar API/engine real).
- `mda-provider::download`: política de URL (HTTPS ou loopback HTTP, rejeita
  query/fragmento/userinfo), URLs/tamanhos fixados, validação de tamanho exato, `.part` +
  rename atômico/limpeza, cancelamento e progresso em chunks com servidor TCP mock local
  (sem baixar de GitHub/HuggingFace).
- `mda-ocm` (resolução de programas) e `mda-win` (`process_tree.rs`/`windows_list.rs`):
  resolução env/PATH/prefixo npm, specs fixadas, sanitização de títulos/detecção de
  navegador/listagem limitada e fallback do guard de Job Object (sem matar processos reais
  nos testes).
- `mda-win::secret`/`hotkey`/`hooks`: validação das chaves DeepSeek e STT (tamanho/
  caracteres), alvos `MultiDiveAI/DeepSeekApiKey` e `MultiDiveAI/SttApiKey`, rótulo do
  atalho global, `DoubleEscapeTracker`/flag de takeover puros e
  semântica de dono obsoleto/liveness de thread;
  testes não gravam credenciais, não registram atalhos reais nem instalam hooks reais no SO
  (comportamento real de hooks/`Esc` 2×/takeover exige validação manual em desktop).
  `mda-provider` testa o fallback de chave do cofre vs `DEEPSEEK_API_KEY`.
- `mda-mcp`: testes puros de JSON-RPC (`initialize`/`ping`/`tools/list`/`tools/call`/
  notificações), schemas das seis ferramentas (`act` rejeita campos de confirmação),
  servidor HTTP loopback com token (401/404/405/400, limites de corpo/headers, deadline,
  headers de segurança, requisições concorrentes com backend bloqueado, limite de 8
  conexões com 503, isolamento de panic de worker e shutdown no drop) e `serve_stdio`;
  nenhuma chamada real de input é feita.
- `mda-ocm`: helpers puros de perfil (allowlist fail-closed sem posicional/flag fora da
  lista de leitura, rejeição de controle/bidi incluindo `U+13440..=U+13455`, limite de 1000
  chars), diretório de projeto (absoluto local, sem UNC/dispositivo, prefixo verbatim
  removido), URL loopback MCP estrita, token seguro para header e preset JSON com redação
  estrutural/`Debug`.
- `mda-win` fixtures: `pipeline_fixture.rs` com frames BGRA sintéticos cobre change gate,
  JPEG, frame ring e latência (sem captura real de tela).
- Verificação executada neste ciclo: `cargo test --workspace` (345 passed, 0 failed, 1
  ignored — teste pré-existente `tests::capture_command_works_on_a_real_desktop` de
  captura real em desktop interativo Windows), `cargo clippy --workspace --all-targets
  -- -D warnings` e `cargo fmt --all -- --check` limpos, e `npm run build` (tsc + Vite,
  emitindo `dist/index.html`, `dist/hud.html` e `dist/overlay.html`) passou. `npm run
  tauri build` foi verificado na árvore anterior (HEAD 081c922: `multidive.exe` release +
  NSIS 3,59 MiB e MSI 5,24 MiB; smoke abriu a janela principal com HUD e overlay ocultos
  em idle) e não foi reexecutado para esta árvore mais nova (pendente/manual). `cargo deny
  check` (cargo-deny 0.22.3) e `cargo audit` (cargo-audit 0.23.0: 0 vulnerabilidades em
  426 dependências) foram verificados anteriormente (tudo ok) e seguem inalterados (sem
  mudança em `Cargo.lock`/versões de dependências); continuam integrados ao CI. Assinatura
  de instalador e validação manual em desktop real (WGC/GDI/UIA/SendInput/hooks, HUD
  flutuante real: visibilidade/click-through/transparência/interação com Drive, voz:
  captura WASAPI real + upload/transcrição em provider STT real + download/transcrição
  offline real do Whisper local, e execuções reais de `opencode`/`npm`) ainda não foram
  executadas.
- Privacidade: normalização/deduplicação de exclusões por processo (sem caminho, limites),
  correspondência com/sem `.exe` e rejeição de alvos excluídos; `ExternalTarget` expõe
  `process_name` (teste puro).
- Integração: provedor fake + desktop fake; fixture de janela Windows para captura/UIA/SendInput.
- Windows CI: type-check + testes de plataforma em desktop real quando habilitado.
- Frontend: `tsc --noEmit` + build Vite; smoke visual/manual.
- Segurança: `cargo audit`/`cargo deny` verificados localmente em 2026-12-16 (cargo-deny
  0.22.3: advisories, bans, licenses e sources ok; cargo-audit 0.23.0: 0 vulnerabilidades
  em 426 dependências) e integrados ao CI; revisão dedicada de regras de risco e privilégios
  pendente neste ciclo. Modelo de ameaças e configuração de deny em
  [`docs/THREAT-MODEL.md`](THREAT-MODEL.md) e `deny.toml`.

## Riscos conhecidos

- Captura/overlay/input no Windows variam entre apps GPU/Chromium, DPI e privilégios
  elevados; WGC + fallback + testes em janela real são obrigatórios. A injeção foreground
  depende de foco/ordem Z: por isso o alvo é revalidado a cada fase e o usuário sempre vence
  via `Esc` 2×/troca de foco; testes automatizados não exercitam SendInput real.
- Latência de nuvem (DeepSeek) é variável; mitigar com captura change-gated, downscale,
  comandos locais instantâneos, streaming incremental e decisor rápido local. O plano
  dry-run tem deadline de 60 s e limites de bytes; streams longos são truncados.
- No Background, a automação depende dos padrões UIA expostos por cada app (nem todo
  controle oferece Invoke/Toggle/Scroll); quando o padrão falta, a saída é o Drive ou
  gerar novo plano. Ações UIA reais não são cobertas por testes automatizados.
- Portar macOS/Linux não é apenas recompilar: captura, permissões, acessibilidade e
  injeção de input exigem backends nativos por SO (ver `docs/ROADMAP.md`).
- HUD flutuante: a janela é não-focável, então seus botões são acionáveis apenas por
  mouse (usuários de teclado usam janela principal, bandeja ou `Ctrl+Alt+Q`); estados
  terminais permanecem visíveis até o próximo plano/parada/modo privado; nem todo comando
  legado valida o label da webview (pré-existente). Visibilidade, transparência,
  click-through e interação real com o Drive no monitor primário exigem validação manual
  em desktop Windows.
- Voz: captura real de microfone WASAPI (formatos do endpoint padrão, nível/VAD/parada
  suave), upload/transcrição em provider STT real (OpenAI/ElevenLabs ou gateway loopback),
  alternância de modo privado/app excluído durante escuta/processamento e saída durante
  transcrição exigem validação manual; o provider escolhido recebe o áudio gravado e um
  request STT em andamento não é interrompido no cancelamento (resultado descartado).

Veja a versão em inglês em [`docs/en/ARCHITECTURE.md`](en/ARCHITECTURE.md).
