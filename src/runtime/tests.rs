use super::*;

#[tokio::test]
async fn partial_events_are_separate_from_the_answer() {
    let data = br#"{"type":"stream_event","event":{"delta":{"text":"partial"}}}
{"type":"result","result":"FINAL: answer"}"#;
    let sink: Progress = std::sync::Arc::new(|s| assert_eq!(s, "partial"));
    assert_eq!(
        PROGRESS
            .scope(sink, read_output(&data[..], true))
            .await
            .unwrap(),
        "FINAL: answer"
    );
    let items =
        br#"{"type":"item.completed","item":{"type":"agent_message","text":"FINAL: reviewed"}}"#;
    assert_eq!(
        read_output(&items[..], true).await.unwrap(),
        "FINAL: reviewed"
    );
}

#[tokio::test]
async fn only_terminal_usage_is_counted() {
    let data = br#"{"type":"stream_event","usage":{"input_tokens":100,"output_tokens":200}}
{"type":"result","usage":{"input_tokens":5,"output_tokens":8}}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":3}}"#;
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let copy = counts.clone();
    let meter: Meter = std::sync::Arc::new(move |a, b| copy.lock().unwrap().push((a, b)));
    METER
        .scope(meter, read_output(&data[..], true))
        .await
        .unwrap();
    assert_eq!(*counts.lock().unwrap(), vec![(5, 8), (10, 3)]);
}

#[tokio::test]
async fn zero_usage_is_reported_and_cache_counters_are_not_added() {
    let data = br#"{"type":"result","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":100}}
{"type":"turn.completed","usage":{"input_tokens":12,"output_tokens":3,"cached_input_tokens":50,"reasoning_output_tokens":2}}"#;
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let copy = counts.clone();
    let meter: Meter = std::sync::Arc::new(move |a, b| copy.lock().unwrap().push((a, b)));
    METER
        .scope(meter, read_output(&data[..], true))
        .await
        .unwrap();
    assert_eq!(*counts.lock().unwrap(), vec![(0, 0), (12, 3)]);
}

#[tokio::test]
async fn missing_usage_does_not_call_the_meter() {
    let data = br#"{"type":"result","usage":{"cache_read_input_tokens":100}}
{"type":"turn.completed"}
{"type":"result","result":"done"}"#;
    let counts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let copy = counts.clone();
    let meter: Meter = std::sync::Arc::new(move |a, b| copy.lock().unwrap().push((a, b)));
    METER
        .scope(meter, read_output(&data[..], true))
        .await
        .unwrap();
    assert!(counts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fragmented_tool_input_shows_description_without_arguments() {
    let data = br#"{"type":"stream_event","event":{"type":"content_block_start","index":2,"content_block":{"name":"Bash"}}}
{"type":"stream_event","event":{"index":2,"delta":{"partial_json":"{\"command\":\"git secret\","}}}
{"type":"stream_event","event":{"index":2,"delta":{"partial_json":"\"description\":\"Check changes\"}"}}}
{"type":"stream_event","event":{"type":"content_block_stop","index":2}}
{"type":"result","result":"done"}"#;
    let (answer, progress) = capture_progress(data).await;
    assert_eq!(answer, "done");
    assert_eq!(progress.trim(), "› Bash  ·  Check changes");
}

async fn capture_progress(data: &[u8]) -> (String, String) {
    let live = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let captured = live.clone();
    let sink: Progress = std::sync::Arc::new(move |part| captured.lock().unwrap().push_str(part));
    let answer = PROGRESS.scope(sink, read_output(data, true)).await.unwrap();
    let progress = live.lock().unwrap().clone();
    (answer, progress)
}

#[tokio::test]
async fn progress_excludes_shell_assignments_and_arguments() {
    let data = br#"{"type":"item.started","item":{"type":"command_execution","command":"TOKEN=private git status"}}
{"type":"item.started","item":{"type":"command_execution","command":"git pull private"}}"#;
    let (_, text) = capture_progress(data).await;
    assert_eq!(
        text.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>(),
        ["› command_execution", "› command_execution  ·  git"]
    );
}

#[tokio::test]
async fn interleaved_blocks_never_reassemble_oversize_input() {
    use serde_json::json;
    let events = [
        json!({"index":1,"content_block":{"name":"Bash"}}),
        json!({"index":2,"content_block":{"name":"Read"}}),
        json!({"index":1,"delta":{"partial_json":"{\"description\":\""}}),
        json!({"index":1,"delta":{"partial_json":"x".repeat(65537)}}),
        json!({"index":2,"delta":{"partial_json":"{\"file_path\":\"src/lib.rs\"}"}}),
        json!({"index":1,"delta":{"partial_json":"misleading\"}"}}),
        json!({"index":2,"type":"content_block_stop"}),
        json!({"index":1,"type":"content_block_stop"}),
    ];
    let data = events
        .map(|event| json!({"type":"stream_event","event":event}).to_string())
        .join("\n");
    let (_, text) = capture_progress(data.as_bytes()).await;
    assert_eq!(text.trim(), "› Read  ·  src/lib.rs\n\n› Bash");
}

#[tokio::test]
async fn noisy_process_keeps_a_bounded_tail() {
    let log = format!("start{}final diagnostic", "x".repeat(4 * LOG_BYTES));
    let output = capture_tail(log.as_bytes()).await.unwrap();
    assert!(output.len() <= LOG_BYTES);
    assert!(output.ends_with("final diagnostic"));
    assert!(!output.contains("start"));
}
