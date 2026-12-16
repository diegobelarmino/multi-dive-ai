use super::*;
use mda_core::{ActionKind, NormalizedPoint};
use mda_provider::{MessageContent, Role, StreamDelta};
use mda_safety::{PolicyConfig, RiskLevel, Verdict};

fn test_config() -> DeepSeekConfig {
    DeepSeekConfig {
        base_url: "https://api.deepseek.com".to_string(),
        model: "deepseek-flash".to_string(),
        api_key: Some("test-key".to_string()),
        max_tokens: Some(2048),
        thinking_disabled: true,
    }
}

fn live_policy() -> PolicyConfig {
    PolicyConfig {
        preview_only: false,
        sensitive_terms: Vec::new(),
    }
}

fn delta(content: &str) -> StreamChunk {
    StreamChunk::Delta(StreamDelta {
        content: Some(content.to_string()),
        reasoning: None,
        finish_reason: None,
    })
}

fn split_content(content: &str, size: usize) -> Vec<StreamChunk> {
    let chars: Vec<char> = content.chars().collect();
    chars
        .chunks(size)
        .map(|piece| {
            let text: String = piece.iter().collect();
            delta(&text)
        })
        .collect()
}

fn text_of(message: &ChatMessage) -> &str {
    match &message.content {
        MessageContent::Text(text) => text.as_str(),
        MessageContent::Parts(_) => panic!("expected text-only message content"),
    }
}

/// Offline transport: records config/messages and replays scripted chunks.
struct FakeTransport {
    chunks: Vec<StreamChunk>,
    error: Option<ProviderError>,
    ignore_stop: bool,
    received_config: Option<DeepSeekConfig>,
    received_messages: Option<Vec<ChatMessage>>,
    flows: Vec<StreamFlow>,
    delivered: usize,
}

impl FakeTransport {
    fn new(chunks: Vec<StreamChunk>) -> Self {
        Self {
            chunks,
            error: None,
            ignore_stop: false,
            received_config: None,
            received_messages: None,
            flows: Vec::new(),
            delivered: 0,
        }
    }

    fn with_error(error: ProviderError) -> Self {
        let mut transport = Self::new(Vec::new());
        transport.error = Some(error);
        transport
    }
}

impl PlannerTransport for FakeTransport {
    fn stream(
        &mut self,
        config: &DeepSeekConfig,
        messages: &[ChatMessage],
        on_chunk: &mut dyn FnMut(StreamChunk) -> Result<StreamFlow, ProviderError>,
    ) -> Result<(), ProviderError> {
        self.received_config = Some(config.clone());
        self.received_messages = Some(messages.to_vec());
        let chunks = std::mem::take(&mut self.chunks);
        for chunk in chunks {
            self.delivered += 1;
            let flow = on_chunk(chunk)?;
            self.flows.push(flow);
            if flow == StreamFlow::Stop && !self.ignore_stop {
                break;
            }
        }
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        Ok(())
    }
}

#[test]
fn build_messages_orders_system_history_and_goal() {
    let history = vec![
        ChatMessage::user_text("what is open?"),
        ChatMessage::assistant_text("{\"action\":\"done\",\"reason\":\"nothing\"}"),
    ];
    let messages = build_dry_run_messages("  open settings  ", None, &history).unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].role, Role::System);
    let system = text_of(&messages[0]);
    assert!(system.contains("DRY-RUN"));
    assert!(system.contains("0..=1000"));
    assert!(system.contains("done"));
    assert_eq!(&messages[1..3], &history[..]);
    assert_eq!(messages[3].role, Role::User);
    let goal_text = text_of(&messages[3]);
    assert!(goal_text.contains("Goal: open settings"));
    assert!(goal_text.contains("No screenshot is attached"));
}

#[test]
fn build_messages_attaches_jpeg_image_part() {
    let messages = build_dry_run_messages("click save", Some(b"abc"), &[]).unwrap();
    assert_eq!(messages.len(), 2);
    let MessageContent::Parts(parts) = &messages[1].content else {
        panic!("expected parts content for screenshot message");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].kind, "text");
    let prompt = parts[0].text.as_deref().unwrap();
    assert!(prompt.contains("Goal: click save"));
    assert!(prompt.contains("0..=1000"));
    assert_eq!(parts[1].kind, "image_url");
    let url = parts[1].image_url.as_ref().unwrap().url.as_str();
    assert_eq!(url, "data:image/jpeg;base64,YWJj");

    // Empty screenshot bytes behave like no screenshot at all.
    let text_only = build_dry_run_messages("click save", Some(&[]), &[]).unwrap();
    assert_eq!(text_only.len(), 2);
    assert!(text_of(&text_only[1]).contains("No screenshot is attached"));
}

#[test]
fn build_messages_validates_goal() {
    assert_eq!(
        build_dry_run_messages("   \n\t", None, &[]).unwrap_err(),
        SessionError::EmptyGoal
    );

    let ok_goal = "é".repeat(MAX_GOAL_CHARS);
    assert!(build_dry_run_messages(&ok_goal, None, &[]).is_ok());

    let long_goal = "é".repeat(MAX_GOAL_CHARS + 1);
    assert_eq!(
        build_dry_run_messages(&long_goal, None, &[]).unwrap_err(),
        SessionError::GoalTooLong {
            actual: MAX_GOAL_CHARS + 1,
            max: MAX_GOAL_CHARS,
        }
    );

    // Goal validation fails before the transport is touched.
    let mut transport = FakeTransport::new(vec![delta("{}")]);
    let err = run_dry_run(
        &mut transport,
        &test_config(),
        "  ",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap_err();
    assert_eq!(err, SessionError::EmptyGoal);
    assert!(transport.received_config.is_none());
}

const MIXED_PLAN: &str = concat!(
    "{\"action\":\"click\",\"x\":500,\"y\":250,\"reason\":\"select field\"}\n",
    "{\"action\":\"type\",\"text\":\"olá mundo\"}\n",
    "{\"action\":\"done\",\"reason\":\"finished\"}\n",
    "{\"action\":\"click\",\"x\":10,\"y\":10,\"reason\":\"should not run\"}\n",
);

#[test]
fn streams_ndjson_across_arbitrary_chunk_splits() {
    let chunks = split_content(MIXED_PLAN, 7);
    let piece_count = chunks.len();
    let mut transport = FakeTransport::new(chunks);
    let mut seen: Vec<(u64, ActionKind)> = Vec::new();
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "select field and type a greeting",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |step: &DryRunStep| {
            seen.push((step.sequence, step.action.kind));
            true
        },
    )
    .unwrap();

    assert_eq!(report.steps.len(), 3);
    // Streaming stopped on the chunk that completed `done`, so the narrative
    // only covers the deltas delivered up to that point.
    assert!(MIXED_PLAN.starts_with(&report.narrative));
    assert!(report
        .narrative
        .ends_with("{\"action\":\"done\",\"reason\":\"finished\"}"));
    assert!(!report.narrative.contains("should not run"));

    assert_eq!(report.steps[0].sequence, 1);
    assert_eq!(report.steps[0].action.kind, ActionKind::Click);
    assert_eq!(
        report.steps[0].action.point,
        Some(NormalizedPoint::new(500, 250).unwrap())
    );
    assert_eq!(
        report.steps[0].action.reason.as_deref(),
        Some("select field")
    );
    assert_eq!(report.steps[0].risk, RiskLevel::Safe);
    assert_eq!(report.steps[0].verdict, Verdict::Allow);

    assert_eq!(report.steps[1].sequence, 2);
    assert_eq!(report.steps[1].action.kind, ActionKind::Type);
    assert_eq!(report.steps[1].action.text.as_deref(), Some("olá mundo"));
    assert_eq!(report.steps[1].risk, RiskLevel::Safe);
    assert_eq!(report.steps[1].verdict, Verdict::Allow);

    assert_eq!(report.steps[2].sequence, 3);
    assert_eq!(report.steps[2].action.kind, ActionKind::Done);
    assert_eq!(report.steps[2].action.reason.as_deref(), Some("finished"));
    assert_eq!(report.steps[2].risk, RiskLevel::Safe);
    assert_eq!(report.steps[2].verdict, Verdict::Allow);

    assert_eq!(
        seen,
        vec![
            (1, ActionKind::Click),
            (2, ActionKind::Type),
            (3, ActionKind::Done)
        ]
    );
    assert!(!report.truncated);
    assert!(!report.stopped_by_callback);
    assert!(!report.saw_done_marker);
    assert_eq!(report.finish_reason, None);
    // Transport honored the Stop returned once the terminal done action landed.
    assert_eq!(transport.flows.last(), Some(&StreamFlow::Stop));
    assert!(transport.delivered < piece_count);
    assert_eq!(report.chunks, transport.delivered as u64);
}

#[test]
fn records_done_marker_and_finish_reason() {
    let mut last = delta("{\"action\":\"click\",\"x\":100,\"y\":200}");
    if let StreamChunk::Delta(inner) = &mut last {
        inner.finish_reason = Some("stop".to_string());
    }
    let mut transport = FakeTransport::new(vec![last, StreamChunk::Done]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "click there",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.finish_reason.as_deref(), Some("stop"));
    assert!(report.saw_done_marker);
    assert_eq!(report.chunks, 2);
    assert_eq!(
        report.narrative,
        "{\"action\":\"click\",\"x\":100,\"y\":200}"
    );
    assert_eq!(
        transport.flows,
        vec![StreamFlow::Continue, StreamFlow::Stop]
    );
    assert_eq!(transport.delivered, 2);
}

#[test]
fn safety_gate_classifies_actions_from_caller_policy() {
    let content = concat!(
        "{\"action\":\"click\",\"x\":100,\"y\":100}\n",
        "{\"action\":\"type\",\"text\":\"rm -rf /\"}\n",
        "{\"action\":\"type\",\"text\":\"del /s /q C:\\\\\"}\n",
        "{\"action\":\"type\",\"text\":\"meu token é abc\"}\n",
        "{\"action\":\"done\",\"reason\":\"ok\"}\n",
    );
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "risky plan",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 5);

    assert_eq!(report.steps[0].risk, RiskLevel::Safe);
    assert_eq!(report.steps[0].verdict, Verdict::Allow);

    assert_eq!(report.steps[1].action.text.as_deref(), Some("rm -rf /"));
    assert_eq!(report.steps[1].risk, RiskLevel::Blocked);
    assert!(matches!(report.steps[1].verdict, Verdict::Block { .. }));

    assert_eq!(
        report.steps[2].action.text.as_deref(),
        Some("del /s /q C:\\")
    );
    assert_eq!(report.steps[2].risk, RiskLevel::Blocked);
    assert!(matches!(report.steps[2].verdict, Verdict::Block { .. }));

    assert_eq!(report.steps[3].risk, RiskLevel::Sensitive);
    assert!(matches!(report.steps[3].verdict, Verdict::Confirm { .. }));

    assert_eq!(report.steps[4].action.kind, ActionKind::Done);
    assert_eq!(report.steps[4].risk, RiskLevel::Safe);
    assert_eq!(report.steps[4].verdict, Verdict::Allow);
}

#[test]
fn preview_only_policy_holds_even_safe_click() {
    let content =
        "{\"action\":\"click\",\"x\":100,\"y\":100}\n{\"action\":\"done\",\"reason\":\"ok\"}\n";
    let policy = PolicyConfig {
        preview_only: true,
        sensitive_terms: Vec::new(),
    };
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "click it",
        None,
        &[],
        policy,
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].risk, RiskLevel::Safe);
    assert!(matches!(report.steps[0].verdict, Verdict::Confirm { .. }));
    // `done` does not mutate the desktop, so preview mode leaves it allowed.
    assert_eq!(report.steps[1].verdict, Verdict::Allow);
}

#[test]
fn callback_false_stops_session_and_transport() {
    let chunks = vec![
        delta("{\"action\":\"click\",\"x\":100,\"y\":200}\n{\"action\":\"type\",\"text\":\"hello\"}\n"),
        delta("{\"action\":\"wait\",\"amount\":5}"),
    ];
    let mut transport = FakeTransport::new(chunks);
    let mut calls = 0usize;
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "stop early",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| {
            calls += 1;
            false
        },
    )
    .unwrap();

    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].action.kind, ActionKind::Click);
    assert!(report.stopped_by_callback);
    assert!(!report.truncated);
    assert_eq!(calls, 1);
    assert_eq!(transport.flows, vec![StreamFlow::Stop]);
    assert_eq!(transport.delivered, 1);
    assert_eq!(report.chunks, 1);
}

#[test]
fn halted_guard_ignores_chunks_from_transport_that_ignores_stop() {
    let chunks = vec![
        delta("{\"action\":\"click\",\"x\":100,\"y\":200}\n"),
        delta("{\"action\":\"wait\",\"amount\":5}\n"),
        StreamChunk::Done,
    ];
    let mut transport = FakeTransport::new(chunks);
    transport.ignore_stop = true;
    let mut calls = 0usize;
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "stop early",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| {
            calls += 1;
            false
        },
    )
    .unwrap();

    assert_eq!(report.steps.len(), 1);
    assert!(report.stopped_by_callback);
    assert_eq!(calls, 1);
    assert_eq!(transport.delivered, 3);
    assert_eq!(report.chunks, 3);
    assert!(!report.saw_done_marker);
    assert_eq!(
        transport.flows,
        vec![StreamFlow::Stop, StreamFlow::Stop, StreamFlow::Stop]
    );
}

#[test]
fn max_steps_truncates_plan() {
    let content = concat!(
        "{\"action\":\"click\",\"x\":1,\"y\":1}\n",
        "{\"action\":\"click\",\"x\":2,\"y\":2}\n",
        "{\"action\":\"click\",\"x\":3,\"y\":3}\n",
        "{\"action\":\"click\",\"x\":4,\"y\":4}\n",
    );
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let options = DryRunOptions {
        max_steps: 2,
        max_stream_chars: DEFAULT_MAX_STREAM_CHARS,
    };
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "click four spots",
        None,
        &[],
        live_policy(),
        &options,
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].sequence, 1);
    assert_eq!(report.steps[1].sequence, 2);
    assert!(report.truncated);
    assert!(!report.stopped_by_callback);
    assert_eq!(report.narrative, content);
    assert_eq!(transport.flows, vec![StreamFlow::Stop]);
}

#[test]
fn max_stream_chars_truncates_and_bounds_narrative() {
    let first = "{\"action\":\"wait\",\"amount\":1}\n";
    assert_eq!(first.chars().count(), 29);
    let overflowing = "{\"action\":\"done\",\"reason\":\"x\"}\n";
    assert!(overflowing.chars().count() > 3);

    let mut transport = FakeTransport::new(vec![delta(first), delta(overflowing)]);
    let options = DryRunOptions {
        max_steps: DEFAULT_MAX_STEPS,
        max_stream_chars: 32,
    };
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "wait briefly",
        None,
        &[],
        live_policy(),
        &options,
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].action.kind, ActionKind::Wait);
    assert_eq!(report.steps[0].action.amount, Some(1));
    assert!(report.truncated);
    assert_eq!(report.narrative, first);
    assert!(report.narrative.chars().count() <= 32);
    assert_eq!(report.chunks, 2);
    assert_eq!(
        transport.flows,
        vec![StreamFlow::Continue, StreamFlow::Stop]
    );
}

#[test]
fn zero_limits_are_handled_gracefully() {
    let content = "{\"action\":\"click\",\"x\":5,\"y\":5}";

    // max_steps = 0 drops the first action and flags truncation.
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let options = DryRunOptions {
        max_steps: 0,
        max_stream_chars: DEFAULT_MAX_STREAM_CHARS,
    };
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "zero steps",
        None,
        &[],
        live_policy(),
        &options,
        &mut |_: &DryRunStep| true,
    )
    .unwrap();
    assert!(report.steps.is_empty());
    assert!(report.truncated);
    assert_eq!(report.narrative, content);

    // max_stream_chars = 0 stops before appending anything.
    let mut transport = FakeTransport::new(vec![delta(content), delta(content)]);
    let options = DryRunOptions {
        max_steps: DEFAULT_MAX_STEPS,
        max_stream_chars: 0,
    };
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "zero chars",
        None,
        &[],
        live_policy(),
        &options,
        &mut |_: &DryRunStep| true,
    )
    .unwrap();
    assert!(report.steps.is_empty());
    assert!(report.truncated);
    assert!(report.narrative.is_empty());
    assert_eq!(report.chunks, 1);
    assert_eq!(transport.delivered, 1);
}

#[test]
fn provider_error_is_surfaced_with_message() {
    let mut transport =
        FakeTransport::with_error(ProviderError::Api("insufficient balance".to_string()));
    let err = run_dry_run(
        &mut transport,
        &test_config(),
        "open notepad",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap_err();

    assert_eq!(
        err,
        SessionError::Provider("API error: insufficient balance".to_string())
    );
    assert_eq!(
        err.to_string(),
        "planner provider error: API error: insufficient balance"
    );
    assert!(transport.received_messages.is_some());
}

#[test]
fn transport_receives_built_messages_and_config() {
    let config = DeepSeekConfig {
        base_url: "https://example.test/v1".to_string(),
        model: "deepseek-vl2".to_string(),
        api_key: Some("test-key".to_string()),
        max_tokens: Some(512),
        thinking_disabled: false,
    };
    let history = vec![
        ChatMessage::user_text("older request"),
        ChatMessage::assistant_text("older reply"),
    ];
    let jpeg: &[u8] = b"\xFF\xD8\xFF\xE0";
    let goal = "open the settings window";

    let mut transport = FakeTransport::new(Vec::new());
    let mut accepted = 0usize;
    let report = run_dry_run(
        &mut transport,
        &config,
        goal,
        Some(jpeg),
        &history,
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| {
            accepted += 1;
            true
        },
    )
    .unwrap();

    let received_config = transport.received_config.as_ref().unwrap();
    assert_eq!(received_config.base_url, config.base_url);
    assert_eq!(received_config.model, config.model);
    assert_eq!(received_config.api_key, config.api_key);
    assert_eq!(received_config.max_tokens, config.max_tokens);
    assert_eq!(received_config.thinking_disabled, config.thinking_disabled);

    let expected = build_dry_run_messages(goal, Some(jpeg), &history).unwrap();
    assert_eq!(
        transport.received_messages.as_deref(),
        Some(expected.as_slice())
    );

    assert_eq!(accepted, 0);
    assert_eq!(
        report,
        DryRunReport {
            steps: Vec::new(),
            narrative: String::new(),
            finish_reason: None,
            saw_done_marker: false,
            truncated: false,
            stopped_by_callback: false,
            chunks: 0,
        }
    );
}

#[test]
fn parser_finish_flushes_trailing_actions_once() {
    // Unterminated outer object: the stream parser cannot emit the inner
    // complete action until `finish()` flushes the buffer.
    let content = "{\"note\": {\"action\":\"wait\",\"amount\":250}";
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "wait a moment",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].sequence, 1);
    assert_eq!(report.steps[0].action.kind, ActionKind::Wait);
    assert_eq!(report.steps[0].action.amount, Some(250));
    assert_eq!(report.narrative, content);
    assert!(!report.truncated);

    // Complete actions leave nothing buffered, so `finish()` adds no duplicates.
    let content = "{\"action\":\"click\",\"x\":1,\"y\":2}\n{\"action\":\"type\",\"text\":\"hi\"}\n";
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "click and type",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();
    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].action.kind, ActionKind::Click);
    assert_eq!(report.steps[1].action.kind, ActionKind::Type);
    assert_eq!(report.steps[1].action.text.as_deref(), Some("hi"));
    assert!(!report.truncated);

    // After a terminal action halts the run, `finish()` is skipped entirely.
    let content =
        "{\"action\":\"done\",\"reason\":\"finished\"}\n{\"note\":{\"action\":\"click\",\"x\":5,\"y\":5}";
    let mut transport = FakeTransport::new(vec![delta(content)]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "finish already",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].action.kind, ActionKind::Done);
}

#[test]
fn reasoning_deltas_are_ignored_for_narrative_and_steps() {
    let reasoning_only = StreamChunk::Delta(StreamDelta {
        content: None,
        reasoning: Some("{\"action\":\"click\",\"x\":1,\"y\":1}".to_string()),
        finish_reason: None,
    });
    let mixed = StreamChunk::Delta(StreamDelta {
        content: Some("{\"action\":\"click\",\"x\":400,\"y\":300}\n".to_string()),
        reasoning: Some("thinking about {\"action\":\"done\"}".to_string()),
        finish_reason: None,
    });
    let content_only = delta("{\"action\":\"wait\",\"amount\":3}");

    let mut transport =
        FakeTransport::new(vec![reasoning_only, mixed, content_only, StreamChunk::Done]);
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "plan with thinking",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| true,
    )
    .unwrap();

    assert_eq!(report.steps.len(), 2);
    assert_eq!(report.steps[0].action.kind, ActionKind::Click);
    assert_eq!(
        report.steps[0].action.point,
        Some(NormalizedPoint::new(400, 300).unwrap())
    );
    assert_eq!(report.steps[1].action.kind, ActionKind::Wait);
    assert_eq!(
        report.narrative,
        "{\"action\":\"click\",\"x\":400,\"y\":300}\n{\"action\":\"wait\",\"amount\":3}"
    );
    assert!(!report.narrative.contains("thinking"));
    assert!(!report.narrative.contains("done"));
    assert!(report.saw_done_marker);
    assert_eq!(report.chunks, 4);
}

struct InterruptedTransport {
    content: String,
}

impl PlannerTransport for InterruptedTransport {
    fn stream(
        &mut self,
        _config: &DeepSeekConfig,
        _messages: &[ChatMessage],
        on_chunk: &mut dyn FnMut(StreamChunk) -> Result<StreamFlow, ProviderError>,
    ) -> Result<(), ProviderError> {
        let _ = on_chunk(delta(&self.content))?;
        Ok(())
    }

    fn flush_trailing(&self) -> bool {
        false
    }
}

#[test]
fn interrupted_transport_does_not_synthesize_trailing_step() {
    let mut transport = InterruptedTransport {
        content: "{\"note\": {\"action\":\"wait\",\"amount\":250}".to_string(),
    };
    let mut seen = 0;
    let report = run_dry_run(
        &mut transport,
        &test_config(),
        "wait a moment",
        None,
        &[],
        live_policy(),
        &DryRunOptions::default(),
        &mut |_: &DryRunStep| {
            seen += 1;
            true
        },
    )
    .unwrap();
    assert!(report.steps.is_empty());
    assert_eq!(seen, 0);
}
