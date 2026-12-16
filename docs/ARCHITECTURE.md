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
- Operações de maior impacto exigem aprovação explícita em duas etapas
  (`run_ocm_command`: nonce de uso único de 10 s vinculado aos argumentos exatos; saída
  redigida; `secrets reveal`/`--value` sempre negados).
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

### `mda-win` — captura e execução aprovada
- Captura: WGC + D3D11 com fallback GDI, JPEG em memória, change gate e frame ring
  (detalhes na implementação e nos testes do crate).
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
  igual ao alvo) antes de injetar. `Esc` duas vezes em até 600 ms (poll por
  `GetAsyncKeyState`), troca de foco ou perda do alvo abortam e soltam modificadores.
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
- `secret.rs`: `WindowsSecretStore` implementa `mda-platform::SecretStore` sobre o Windows
  Credential Manager (alvo `MultiDiveAI/DeepSeekApiKey`). `validate_api_key` apara e limita
  a chave (8–512 chars, sem espaços/controle); valores nunca são logados nem devolvidos ao
  frontend.
- `hotkey.rs`: registra `Ctrl+Alt+Q` via `RegisterHotKey` numa thread própria com message
  loop (`GetMessageW`); o handle desregistra ao ser solto. Falha de registro (atalho em uso
  ou fora do Windows) é retornada ao chamador e não derruba o app. O app Tauri usa esse
  callback, o ícone de bandeja (Mostrar/Parar plano-percepção/Sair) e o fechamento da janela
  principal para ocultar na bandeja; `trigger_global_stop` cancela o dry-run ativo, para a
  percepção, limpa o overlay e emite `app://global-stop` (sem injetar input).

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
   própria janela principal durante uma captura nova (um guard RAII restaura mostrar+foco
   em sucesso, erro, cancelamento ou drop) e usa esse frame JPEG só em memória. Não existe
   cache de frames: a percepção guarda apenas o último evento para a UI (limpo ao parar) e
   nunca há reaproveitamento de frame antigo.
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
   e `clientToken` (token por execução gerado no frontend, que filtra eventos pelo token e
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
   `ExecutionState.phase` (idle/planning/executing, com guard RAII). Apps excluídos e o
   toggle de replanejamento automático são persistidos em `%APPDATA%\MultiDiveAI\settings.json`
   (modo privado não é persistido). No modo contínuo, após um passo aprovado ser executado,
   o frontend agenda `run_dry_run_plan(continueCycle=true)` com o mesmo objetivo e frame novo.
2. `execute_plan_step(planId, sequence, clientToken, confirmRisk, confirmationToken)` só
   aceita modo **Background** ou **Drive** (nunca Preview/Guide), token não vazio e fase
   idle. Valida id do plano/token, passo existente e não executado, não
   `Blocked`/`Done`/`Ask`, reavalia a ação com o `SafetyGate` atual e exige que o alvo salvo
   (handle + PID + bounds) ainda seja o alvo externo atual; senão é preciso gerar um novo
   plano. Só o monitor principal é usado. `set_execution_mode` alterna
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
5. Em Drive, `Esc` duas vezes (600 ms) ou troca de foco interrompem e liberam modificadores;
   em Background, `Esc` 2× interrompe cliques/scroll/espera e o alvo é revalidado por
   handle/PID/bounds. Um passo executado durante o qual o plano mudou retorna erro pedindo
   novo plano. A barra de execução da UI mostra dicas por modo e a barra lateral indica
   Preview/Guide/Background/Drive ativo. O cartão "Árvore acessível do alvo" chama
   `get_uia_snapshot(refresh?)` sob demanda (snapshot cacheado em memória e invalidado
   quando o alvo/plano muda; nada de valores ou frames é logado).
6. Em **Guide**, `show_guide_step(planId, sequence, clientToken)` valida modo, fase e
   token, converte o passo numa anotação normalizada (anel/ripple no ponto aprovado ou nota
   textual no centro do alvo), exige que o alvo atual ainda seja a mesma janela aprovada no
   plano (handle + PID + bounds; senão pede novo plano), posiciona o overlay no monitor
   primário (mesmo espaço normalizado do planner/screenshot) e mostra a janela `overlay`
   click-through (`set_ignore_cursor_events`, não-focável), emitindo
   `overlay://annotations`. `src/overlay.ts` desenha anel, ripple ou nota sem capturar tela;
   nada é injetado nem executado. `hide_overlay`, troca de modo (que também limpa
   confirmações pendentes), novo plano, mudança/fechamento do alvo ou parada limpam o
   overlay.

## Segurança e privacidade

- OCM mutante exige confirmação humana em duas etapas na UI principal (nonce de uso único
  10s vinculado aos argumentos; `run_ocm_command` só aceita chamadas da janela `main`; a
  confirmação é uma barreira de UX/consentimento, não um sandbox de OS contra código local
  malicioso), saída sempre redigida, `secrets reveal`/`--value` sempre negados.
- Modelo nunca pode aprovar a si mesmo; confirmação vem do usuário/UI.
- Bloqueio de `type` em campos de senha e comandos destrutivos; modos `Preview` e `Guide`
  não executam nada; `Background` usa apenas padrões UIA sem injeção de input (rejeitando
  DoubleClick e elementos offscreen/ocultos); `Guide` só desenha anotações num overlay
  click-through; `Drive` exige consentimento explícito para SendInput no alvo em primeiro
  plano.
- Execução aprovada é fail-closed: confirmação em duas etapas com nonce emitido pelo
  backend (5 s, uso único) para sensível/destrutivo, reavaliação fresca do `SafetyGate`,
  vínculo ao alvo em foco (handle + PID + bounds), `WindowFromPoint` em cliques/scroll no
  Drive, limpeza de modificadores e interrupção por `Esc` 2× em 600 ms ou troca de foco.
  Background revalida handle/PID/bounds, rejeita campos de senha/desabilitados/outro
  processo e não ativa a janela. Snapshots UIA nunca leem valores nem nome/id de senhas.
  Bloqueados nunca rodam; o próprio app e a shell nunca são alvo.
- Chaves apenas em env ou cofre do SO; saída de CLI redigida; logs de auditoria sem segredos.
  O cartão Modelo & Provider salva/remove a chave do DeepSeek no Windows Credential Manager
  (`save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status`), nunca devolve o
  valor à UI e mantém `DEEPSEEK_API_KEY` com prioridade quando definido.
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
- Sem gravação de tela/áudio por padrão; retenção opcional de transcrição/resumo
  apenas para diagnóstico local. O plano dry-run usa screenshot opt-in (padrão
  desligado, captura nova com a janela oculta), não mantém cache de frames e
  sanitiza/trunca erros do provider.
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
  OCM com aprovação, e de `set_preview_mode`.
- `mda-win::secret`/`hotkey`: validação da chave (tamanho/caracteres), alvo apenas para
  DeepSeek, rótulo do atalho global; testes não gravam credenciais nem registram atalhos
  reais no SO. `mda-provider` testa o fallback de chave do cofre vs `DEEPSEEK_API_KEY`.
- Privacidade: normalização/deduplicação de exclusões por processo (sem caminho, limites),
  correspondência com/sem `.exe` e rejeição de alvos excluídos; `ExternalTarget` expõe
  `process_name` (teste puro).
- Integração: provedor fake + desktop fake; fixture de janela Windows para captura/UIA/SendInput.
- Windows CI: type-check + testes de plataforma em desktop real quando habilitado.
- Frontend: `tsc --noEmit` + build Vite; smoke visual/manual.
- Segurança: `cargo audit`/`cargo deny`, revisão dedicada de regras de risco e privilégios.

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

Veja a versão em inglês em [`docs/en/ARCHITECTURE.md`](en/ARCHITECTURE.md).
