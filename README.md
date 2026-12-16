# MultiDive AI

**Português** | [English](README.en.md)

Agente de desktop leve para **Windows**, construído em **Rust + Tauri 2 + WebView2**,
inspirado pela experiência em tempo real do Skydive da OpenAI. Controla o desktop por
texto ou voz, vê a tela de forma contínua, age com segurança e conversa com modelos em
nuvem como **DeepSeek** — além de controlar o **opencode-master**.

> **Clean-room:** este projeto é escrito do zero. Estudamos a arquitetura de projetos
> open-source existentes apenas como referência de ideias; nenhum código deles é copiado.
> Veja [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md).

## Objetivos

- **Windows primeiro:** captura nativa (Windows Graphics Capture + fallback), UI Automation,
  SendInput com proteção de foco/oclusão, bandeja, atalho global e overlay transparente.
- **Leve e rápido:** Rust no núcleo, Tauri 2 + WebView2 na UI, sem Electron nem Python
  embutido; alvo de instalador enxuto e baixo consumo de memória.
- **Modelos em nuvem e locais:** DeepSeek (`deepseek-flash`) como provider principal,
  OpenAI-compatible, Ollama/LM Studio; voz local ou em nuvem.
- **Seguro por padrão:** modo Preview/Dry-run por padrão, confirmação para ações
  destrutivas ou sensíveis, `Esc` duas vezes, prioridade total do input do usuário,
  segredos no Windows Credential Manager/DPAPI e política fail-closed.
- **Integrado ao opencode-master:** o app controla o OCM/OpenCode via CLI tipada,
  automação de janela e MCP bidirecional.
- **Preparado para macOS e Linux:** o núcleo é multiplataforma e as APIs de sistema
  ficam atrás de traits em `mda-platform`; o MVP é Windows, com portas nativas depois.

## Stack

| Camada | Tecnologia |
| --- | --- |
| App desktop | Tauri 2 + WebView2 (Windows), WKWebView/WebKitGTK no futuro |
| Frontend | Vite + TypeScript puro + CSS próprio (sem framework pesado) |
| Núcleo | Workspace Rust (`mda-core`, `mda-safety`, `mda-provider`, `mda-session`, `mda-mcp`, `mda-ocm`, `mda-platform`, `mda-win`) |
| Windows | `windows` crate: WGC/D3D11, UI Automation, SendInput, WASAPI, WIC |
| Modelos | DeepSeek Chat Completions SSE (`deepseek-flash`, visão, thinking off); clientes HTTP/SSE em `ureq` + rustls (bloqueante) e `reqwest` + rustls/tokio (assíncrono cancelável no plano) |
| Voz | WASAPI + STT local opcional (Whisper/ONNX) ou DeepSeek ASR |
| MCP | Servidor local stdio/HTTP com token bearer, mesmo safety gate |
| Segredos | Windows Credential Manager / DPAPI; env `DEEPSEEK_API_KEY` também suportada |

## Status atual (em construção)

- **Fase 0 concluída:** núcleo Rust, safety gate fail-closed, payload/SSE DeepSeek, ponte OCM com allowlist/redação, UI Tauri elegante, CI e instaladores NSIS (~3,6 MiB) / MSI (~5,2 MiB).
- **Fase 1 concluída (implementação):** captura real **Windows Graphics Capture + D3D11** com fallback **GDI**, **sessão WGC persistente** e **loop change-gated (~4 fps + heartbeat)** validados em desktop 1920×1080; em release, captura estável em ~3 ms + encode ~6 ms por frame emitido (~1 ms de tick médio). UI tem prévia sob demanda e **percepção contínua ao vivo** com telemetria (`StreamStats` inclui janelas limitadas de latência recente: captura, encode, tick e intervalo de emissão), tudo em memória. Testes de fixture determinísticos (`crates/mda-win/tests/pipeline_fixture.rs`) cobrem change gate, JPEG, frame ring e estatísticas de latência com frames sintéticos; captura real/WGC/GDI permanece validada manualmente em desktop.
- **Planner dry-run DeepSeek:** transporte HTTP/SSE real (`mda-provider` + `mda-session`) com `deepseek-flash` em streaming via cliente assíncrono cancelável; o cartão **Plano dry-run com DeepSeek** mostra os passos e o veredito do safety gate (`allow`/`confirm`/`block`) sem executar nada durante o planejamento, com screenshot **opt-in** (desligado por padrão, captura nova com a janela principal e o HUD ocultos), `Cancelar` responsivo (o stream é descartado em ~25 ms) e um plano por vez. Cancelar antes do envio não faz upload; frames não são armazenados em cache nem gravados.
- **Credencial DeepSeek no cofre do Windows:** o cartão Modelo & Provider salva/remove a chave no **Windows Credential Manager** (alvo `MultiDiveAI/DeepSeekApiKey`) sem nunca devolvê-la à UI; `DEEPSEEK_API_KEY` no ambiente tem prioridade. A chave é validada (8–512 chars, sem espaços/controle), redigida em logs/erros e usada pelo plano dry-run.
- **Ciclo de replanejamento:** depois de executar ao menos um passo aprovado, **Continuar ciclo** reenvia o mesmo objetivo + um frame novo (opt-in) + o resumo dos passos já executados (até 24) ao `deepseek-flash`, gerando o próximo plano sem repetir ações; o toggle persistente **Replanejar ao executar (contínuo)** dispara esse próximo ciclo automaticamente após cada passo aprovado. Cada passo continua exigindo aprovação explícita.
- **Multi-monitor e persistência:** o plano é vinculado ao monitor do alvo (captura, coordenadas, overlay e execução usam a mesma geometria; se o monitor mudar, é preciso gerar novo plano). Apps excluídos e a preferência de replanejamento automático são salvos em `%APPDATA%\MultiDiveAI\settings.json` (modo privado não é persistido).
- **Bandeja e atalho global:** o ícone de bandeja oferece Mostrar, Parar plano/percepção e Sair; fechar a janela principal oculta para a bandeja. `Ctrl+Alt+Q` funciona com o app em segundo plano e cancela o plano ativo, para a percepção contínua e limpa o overlay.
- **Privacidade, exclusões e pré-visualização:** o cartão **Privacidade & Exclusões** ativa o modo privado (bloqueia plano, captura, percepção, UIA, overlay e execução; para a percepção e limpa alvo/caches/plano) e mantém uma lista de executáveis excluídos (ex.: `notepad.exe`) que nunca viram alvo. Cada passo do plano tem **Pré-visualizar**, que destaca o passo no overlay a partir de qualquer modo sem executar nada.
- **Execução aprovada (Drive):** no modo Drive, cada passo do último plano tem o botão **Executar**; passos sensíveis/destrutivos exigem confirmação em duas etapas (nonce emitido pelo backend, 5 s), o alvo é a última janela externa em foco e é revalidado (handle + PID + bounds), e teclado/mouse físicos, `Esc` duas vezes (inclusive durante a janela de ativação do alvo) ou troca de foco interrompem. Passos bloqueados nunca executam; nada roda em Preview.
- **Background com UI Automation:** o modo Background executa passos aprovados sem mover o mouse nem injetar teclado — clique via `Invoke`/`Toggle`/`SelectionItem`/`ExpandCollapse`, botão direito via `ExpandCollapse`, scroll via `ScrollPattern` e `wait` interrompível; teclado/mouse físicos ou `Esc` 2× também interrompem. O cartão **Árvore acessível do alvo** lê um snapshot limitado da árvore UIA sem expor senhas nem valores; duplo clique, teclado e movimento continuam exigindo Drive.
- **Guide com overlay nativo:** o modo Guide destaca o passo escolhido num overlay transparente always-on-top e click-through (`overlay://annotations`), posicionado no monitor primário com anel/ripple no ponto ou nota textual; nada é executado nem injetado, e o overlay fecha ao trocar de modo, gerar novo plano, mudar/fechar o alvo ou clicar em **Ocultar overlay**.
- **OCM com aprovação em duas etapas:** o cartão opencode-master executa comandos allow-list direto (sem shell) com saída redigida; comandos mutantes (`rules add`, `skills enable`, `secrets exec`…) retornam `approval_required` com nonce de uso único (10 s) vinculado aos argumentos exatos e só rodam ao confirmar; a classificação é fail-closed (comandos mistos como `rules`/`skills`/`mcp`/`worktree` só são permitidos sem argumentos ou com subcomando e flags de leitura allow-list; comandos de leitura só sem argumentos ou com flags de leitura; qualquer outro argumento exige aprovação) e `secrets reveal`/`--reveal` e flags `--value*` continuam sempre negados.
- **Onboarding e hooks de baixo nível:** na primeira execução, um diálogo guiado (`role=dialog`, `aria-modal`) mostra modo de execução, presença/origem da chave DeepSeek, atalho global e status dos hooks; **Concluir configuração** persiste `onboardingCompleted` em `%APPDATA%\MultiDiveAI\settings.json` (modo privado continua não persistido) e **Agora não**/`Esc` dispensam só na sessão. Hooks `WH_KEYBOARD_LL`/`WH_MOUSE_LL` são apenas de observação (nunca suprimem input, ignoram eventos injetados incluindo flags de baixa integridade, `Esc` 2× em 600 ms ignora auto-repeat e exige soltar/pressionar em worker limitado) e sinalizam takeover global para Drive/Background; cada registro tem dono/geração e liveness da thread (teardown antigo não limpa um registro novo nem sinaliza thread morta) e é desmontado no encerramento do app; `Ctrl+Alt+Q` e o polling continuam. Não há prompt de permissão de captura/acessibilidade do SO neste build Windows; o comportamento real dos hooks ainda exige validação manual em desktop.
- **Servidor MCP local e preset OCM:** o cartão **OCM Automação & MCP** inicia/para um servidor MCP HTTP em loopback (`http://127.0.0.1:<porta efêmera>/mcp`) com bearer token de 32 bytes mantido só em memória (comparação em tempo constante, nunca exibido/logado/retornado no status), ferramentas `observe`, `screenshot`, `act`, `run_goal`, `status` e `stop`, limites de 1 MiB de corpo / 8 KiB de headers, deadline de 5 s na leitura da conexão (headers/corpo) com timeout de socket de 2 s, `Cache-Control: no-store` + `X-Content-Type-Options: nosniff` e sem CORS permissivo. `run_goal` só gera plano dry-run (sem executar) e devolve `clientToken` não secreto; planos criados via MCP são dry-run only e `act` os recusa — a UI do MultiDive não carrega planos de origem MCP, então para executar é preciso gerar o plano pela UI do MultiDive AI (planos criados na UI podem ser executados por quem tiver o `clientToken` emitido por ela). `act` só executa passos de planos criados/aprovados na UI pelo mesmo `execute_plan_step`, nunca se autoconfirma (sensível/destrutivo retorna `needs_confirmation` sem token/nonce e a confirmação ocorre só na UI) e só limpa a confirmação pendente quando plano/sequência/nonce coincidem. O shutdown é checado antes de despachar o handler e a resposta é suprimida se ele ocorrer durante a chamada; uma chamada de backend já despachada não é limitada pelo deadline de 5 s (ex.: `run_goal` usa o timeout de 60 s do provider; a execução é limitada pelas próprias ações) e pode continuar após `stop_mcp_server` até esse limite. **Gerar preset OCM** (clique explícito) mostra por padrão o JSON redigido do OCM/OpenCode para o servidor `multidive`, sem o token; o preset completo com `Authorization: Bearer <token>` só aparece ao clicar em **Revelar preset completo (contém token)**, com aviso de segredo, fica só em memória da página e é limpo/ocultado em erro ou quando o servidor para.
- **Automação OCM e abertura de projeto:** o perfil allow-list `orchestrate`/`plan` digita `/orchestrate`/`/plan` (com tarefa opcional) e Enter na última janela externa em foco apenas no modo **Drive**, com `SafetyGate` fresco nos dois passos, confirmação em duas etapas (nonce de uso único de 5 s vinculado a comando/perfil/alvo), bloqueio em Preview/Guide/Background/modo privado, checagem da lista de apps excluídos antes de emitir qualquer nonce de confirmação e recheque imediatamente antes de digitar, além de checagem de takeover entre digitar e Enter. **Abrir no OpenCode** inicia `MDA_OPENCODE_BIN` ou `opencode` sem shell, usando o diretório do projeto como `current_dir`, somente janela principal e sem modo privado (remove o prefixo verbatim `\\?\C:\...` -> `C:\...` e rejeita `\\?\UNC\...`, `\\?\Volume{...}` e caminhos UNC/dispositivo).
- **Interface redesenhada e sidebar recolhível:** paleta escura premium (fundo `#080E1B`, sidebar `#0B1424`, superfície `#111C30`, borda `#243651`, primária `#0878F9`, ciano `#34D9E8`, sucesso `#16C784`, aviso `#F5B942`, perigo `#F05D67`, texto `#F1F5FC`, discreto `#91A1B8`), sidebar de 220px com navegação ativa, grade de conteúdo em 2 colunas responsiva de 1280×720 a 1920×1080/DPI, cartões/controles padronizados, onboarding reformulado e paleta do overlay atualizada. Os 110 IDs/handlers originais e os comandos IPC foram preservados; entraram o contador do prompt (`0 / 2000`, `#prompt-count`) e o CTA **Gerar plano agora** (`#plan-empty-cta`) no estado vazio do plano usando o mesmo fluxo. O detalhe dos recursos (`<p>`) permanece no DOM, oculto visualmente na faixa compacta do roteiro. O botão `#sidebar-collapse-btn` alterna `.shell.sidebar-collapsed` (sidebar de 68px só com ícones, rótulos/meta/prévia compacta ocultos), atualiza `aria-expanded`/`aria-label` e guarda a preferência apenas em `localStorage["multidive.sidebarCollapsed"]` (só UI); fica oculto em telas ≤900px, onde a sidebar vira horizontal.
- **HUD flutuante minimizado:** janela Tauri `hud` (`hud.html`, `src/hud.ts`, `src/hud.css`, entrada múltipla no Vite) de 480×88, transparente, sem decoração, always-on-top, fora da barra de tarefas, oculta em idle e não-focável (`focusable=false`, nunca `set_focus`), posicionada no canto superior direito do monitor primário com margem de 24px pelo backend (`sync_hud_window`). É só uma projeção do estado existente — sem segundo motor, polling ou captura nova: o estado vem de `AppState`/`last_plan`/fase e é emitido em `hud://state` (`emit_to("hud", ...)` com fallback global) em transições reais (`planning`/`executing`/`awaiting_approval`/`completed`/`error`/`stopped`/`idle`, modo privado, troca de modo, parada global, cancelamento). Comandos: `get_hud_state` (leitura, `HudState` camelCase com status/title/detail/goal/planId/totalSteps/completedSteps/currentStep/progressPercent/pauseSupported/mode/privateMode/updatedAtMs), `hud_stop` e `hud_show_main` (restritos às webviews `hud`/`main`; o primeiro chama `trigger_global_stop`, o segundo mostra/foca a janela principal). O HUD nunca confirma ações sensíveis/destrutivas e não carrega nonces, `clientToken` nem segredos; textos são redigidos/truncados (≤140 no detalhe, ≤120 no objetivo); o progresso usa só etapas executáveis (exclui `Blocked`/`Done`/`Ask`; 100% quando todas terminam, oculto quando não há nenhuma) enquanto `totalSteps`/`completedSteps` são as contagens reais; **Pausar** fica desabilitado (`pauseSupported=false`, sem backend de pausa), **Parar** usa a parada global (`Ctrl+Alt+Q`/bandeja/janela principal continuam) e **Expandir** abre a janela principal. Durante a execução (`executing`) o HUD fica click-through para os cliques do Drive chegarem ao alvo; na captura opt-in do plano ele é ocultado junto com a janela principal (`WindowRevealGuard` + `hud_capture_suppressed`, sincronizado pelo mutex folha `hud_window_sync`) para nunca aparecer nos frames enviados ao DeepSeek. Em modo privado o HUD some e overrides terminais obsoletos são limpos; parada global em idle não abre o HUD. A capability `default` inclui `hud` apenas com `core:default` e o CSP não mudou. Limitações conhecidas: os botões do HUD são só de mouse (janela não-focável; teclado usa janela principal/bandeja/atalho), estados terminais ficam visíveis até o próximo plano/parada/modo privado e nem todo comando legado valida o label da webview (pré-existente); visibilidade, click-through, transparência e interação real com o Drive exigem validação manual no desktop.
- **Próximos passos:** voz, validação manual em desktop real (captura/WGC/GDI/UIA/SendInput/hooks e HUD flutuante real: visibilidade/click-through/transparência/interação com Drive), assinatura Authenticode + beta e portas macOS/Linux. A política de dependências (`cargo deny check`/`cargo audit`) foi verificada localmente em 2026-12-16 (cargo-deny 0.22.3: tudo ok; cargo-audit 0.23.0: 0 vulnerabilidades em 426 dependências) e está integrada ao CI. Verificação do código atual em 2026-12-16: `cargo test --workspace` com 258 testes passando e 1 ignorado (captura manual em desktop real), clippy/fmt/`npm run build` (`dist/hud.html` emitido) ok e `npm run tauri build` gerando `multidive.exe` release + NSIS (3,59 MiB) e MSI (5,24 MiB); o smoke do executável release abriu a janela principal com HUD e overlay ocultos em idle.

## Estrutura inicial

```text
multi-dive-ai/
├─ src/                    # UI Vite/TypeScript (janela principal + HUD flutuante + overlay)
├─ src-tauri/              # Casca Tauri 2 (Rust, config, capabilities, ícones)
├─ crates/
│  ├─ mda-core/            # Tipos, ações, respostas, coordenadas normalizadas
│  ├─ mda-safety/          # Política de risco, regras Windows, confirmação fail-closed
│  ├─ mda-provider/        # DeepSeek, payload multimodal, parser SSE incremental
│  ├─ mda-session/         # Prompt do planner e loop dry-run em streaming (sem injetar input)
│  ├─ mda-mcp/             # Núcleo MCP JSON-RPC local (6 ferramentas), HTTP loopback com bearer e stdio
│  ├─ mda-ocm/             # Ponte tipada/allowlist do CLI ocm + helpers de perfil/preset/validação
│  ├─ mda-platform/        # Traits de captura, input, a11y, áudio, overlay, segredos
│  └─ mda-win/             # WGC + D3D11 + fallback GDI, JPEG, change gate, hooks LL, SendInput (Drive) e UIA (Background)
├─ docs/
│  ├─ ARCHITECTURE.md      # Arquitetura detalhada (PT-BR)
│  ├─ en/ARCHITECTURE.md   # Architecture (EN)
│  ├─ CLEAN-ROOM.md        # Referências e política clean-room
│  └─ ROADMAP.md           # Fases até o MVP Windows + portabilidade
├─ Cargo.toml              # Workspace Rust
└─ package.json            # Scripts do frontend/Tauri
```

## Desenvolvimento

Pré-requisitos: Node.js 20+, Rust estável (MSVC), WebView2 (já presente no Windows 11)
e Visual Studio Build Tools com C++.

```bash
npm install
npm run dev          # Vite em http://localhost:1420
npm run tauri dev    # App Tauri em modo desenvolvimento
npm test             # Testes Rust do workspace
npm run build        # Build do frontend
npm run tauri build  # Instalador Windows (NSIS/MSI)
```

## Configuração DeepSeek

- Base URL: `https://api.deepseek.com`
- Modelo de visão/planner: **`deepseek-flash`** (V4.1-Flash-1214, imagens + tool calls + JSON)
- `deepseek-v4-pro` é texto-only e é rejeitado pelo planejador de tela.
- Streaming SSE com `thinking: { "type": "disabled" }` para baixa latência.
- Dois clientes HTTP/SSE reais com a mesma política: `DeepSeekClient` bloqueante (`ureq` 2 + rustls) e `DeepSeekAsyncClient` assíncrono (`reqwest` 0.12 rustls + tokio), usado pelo plano Tauri para descartar o stream em cancelamento/parada. HTTPS para hosts remotos e HTTP só em loopback, sem redirects, deadline total de 60 s no plano, limite de 2 MiB de resposta e 1 MiB de buffer SSE; erros sanitizados e truncados.
- Chave: `DEEPSEEK_API_KEY` no ambiente (tem prioridade) ou salva pelo cartão **Modelo & Provider** no cofre do Windows Credential Manager; nunca em arquivo do repositório e nunca exibida de volta pela UI.
- **Plano dry-run:** só envia o objetivo (e, se o switch **opt-in** estiver ligado, um frame JPEG capturado na hora com a janela principal e o HUD ocultos) ao clicar em **Plano DeepSeek**. Cada ação planejada passa pelo safety gate e chega em streaming na lista de passos com risco e veredito; os eventos `plan://step` são correlacionados por execução (`planId`/`clientToken`) e deduplicados por sequência. O plano sozinho não injeta nada no desktop; cancelar antes do envio não faz upload. Um plano por vez, com `Cancelar`; não há cache de frames e nada é gravado.

## Modos e execução aprovada (Guide, Background e Drive)

- O app inicia em **Preview** (modo padrão): nada é executado no desktop. Os modos são **Preview**, **Guide**, **Background** e **Drive**; a troca é explícita e fica bloqueada durante uma execução. O switch de Preview sincroniza Preview ↔ Drive.
- Com um plano concluído, cada passo elegível mostra **Executar** (ou **Destacar** em Guide); `Done`, `Ask` e passos `blocked` não podem ser executados (bloqueado nunca roda). Um plano novo invalida o anterior e um passo executado não roda de novo.
- Em **Guide** (não executa nada), **Destacar** envia `show_guide_step` e o app mostra a anotação (anel/ripple ou nota) no overlay transparente always-on-top e click-through, posicionado no monitor do alvo; a janela não captura cliques nem ativa o alvo. O overlay é limpo ao trocar de modo, gerar novo plano ou clicar em **Ocultar overlay**.
- Passos sensíveis/destrutivos exigem **duas etapas**: o primeiro clique pede uma confirmação emitida pelo backend (nonce de uso único de 128 bits, validade de 5 s; tentativa falha invalida o nonce); o segundo clique confirma. `confirmRisk` sozinho é rejeitado.
- O alvo é a última janela externa em foco (em memória; nunca o próprio app, janelas invisíveis ou a shell), identificado por **handle + PID + retângulo da janela**: mover/redimensionar, trocar de janela ou de foco exige gerar um novo plano.
- Em **Drive** (SendInput), a execução reativa e revalida a janela exata no primeiro plano, usa apenas o monitor principal e verifica `WindowFromPoint` para cliques/scroll; `Esc` duas vezes em até 600 ms, troca de foco ou perda do alvo interrompem e limpam modificadores.
- Em **Background**, o executor valida handle + PID + bounds do alvo e usa só padrões UIA (sem `SendInput`, `SetCursorPos` ou `SetForegroundWindow`), rejeitando campos de senha, elementos desabilitados/offscreen/outro processo, área em branco e ações de duplo clique/teclado/movimento (`double_click`/`type`/`key`/`hotkey`/`move` exigem Drive; a UI desabilita esses passos no Background e o backend é autoritativo). O snapshot UIA é limitado (profundidade/nós; a UI usa 4/até 80), nunca lê `ValuePattern.CurrentValue` e oculta nome/id de senhas.
- A injeção real (SendInput/UIA) roda só no Windows; os testes automatizados cobrem validação/mapeamento/limites/gating puros (sem SendInput real nem ações UIA reais). Ações Background e padrões UIA ao vivo ainda precisam de verificação manual em apps reais.

## Integração com opencode-master

O `mda-ocm` expõe comandos permitidos do CLI `ocm` (`doctor`, `list`, `models`, `skills`,
`rules`, `mcp`, `memory`, `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`,
`tools`, `secrets exec`), com saída redigida e sem shell. Comandos mutantes exigem
confirmação explícita em duas etapas na UI (`run_ocm_command` emite nonce de uso único de
10 s vinculado aos argumentos exatos; `secrets reveal`/`--value` são sempre negados).
O app também oferece um perfil de automação para abrir o OpenCode/OCM (diretório do
projeto via `MDA_OPENCODE_BIN` ou `opencode`, sem shell) e digitar `/orchestrate`/`/plan`
na janela do OpenCode apenas no modo Drive (com `SafetyGate` fresco e confirmação em duas
etapas quando o texto for sensível/destrutivo). O servidor MCP local (`mda-mcp`) expõe as
ferramentas `observe`, `screenshot`, `act`, `run_goal`, `status` e `stop` em loopback com
bearer token de sessão; pelo cartão **OCM Automação & MCP** você inicia/para o servidor e
gera o preset JSON do OCM/OpenCode para o servidor `multidive` — a versão redigida
aparece por padrão e o token só aparece no preset completo após um clique explícito em
**Revelar preset completo (contém token)** com aviso de segredo; `act` só executa planos
criados/aprovados na UI (recusa planos do `run_goal` via MCP, que são dry-run only e não são
carregados pela UI — para executar via MCP, gere o plano pela UI do MultiDive AI) e nunca
confirma ações sensíveis/destrutivas por conta própria (a confirmação é feita na UI do MultiDive).

## Documentação

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) · [`docs/en/ARCHITECTURE.md`](docs/en/ARCHITECTURE.md)
- [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md)
- [`docs/ROADMAP.md`](docs/ROADMAP.md)
- [`docs/THREAT-MODEL.md`](docs/THREAT-MODEL.md)

## Licença e propriedade

MIT © 2026 Diego Belarmino. O código-fonte, prompts, UI, testes e documentação deste
repositório são de autoria própria (clean-room); veja [`LICENSE`](LICENSE),
[`NOTICE`](NOTICE) e [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md). Nomes de terceiros
(DeepSeek, OpenAI, opencode-master, Windows, Tauri, WebView2 etc.) pertencem aos
respectivos donos e são citados apenas para identificação, sem afiliação ou endosso.
Contribuições são bem-vindas seguindo [`CONTRIBUTING.md`](CONTRIBUTING.md); consulte
também a [`SECURITY.md`](SECURITY.md).
