use tokio::io::{AsyncBufReadExt, BufReader};

pub(crate) type Progress = std::sync::Arc<dyn Fn(&str) + Send + Sync>;
tokio::task_local! {pub(crate) static PROGRESS: Progress;}

pub(crate) type Meter = std::sync::Arc<dyn Fn(u64, u64) + Send + Sync>;
tokio::task_local! {pub(crate) static METER: Meter;}

pub async fn read_output(
    reader: impl tokio::io::AsyncRead + Unpin,
    structured: bool,
) -> std::io::Result<String> {
    let mut lines = BufReader::new(reader).lines();
    let mut result = String::new();
    let report = |text: &str| {
        let _ = PROGRESS.try_with(|f| f(text));
    };
    while let Some(line) = lines.next_line().await? {
        if !structured {
            result.push_str(&line);
            result.push('\n');
            report(&format!("{line}\n"));
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if matches!(v["type"].as_str(), Some("result" | "turn.completed")) {
            let u = &v["usage"];
            if let (Some(input), Some(output)) =
                (u["input_tokens"].as_u64(), u["output_tokens"].as_u64())
            {
                let _ = METER.try_with(|meter| meter(input, output));
            }
        }
        match v["type"].as_str().unwrap_or_default() {
            "stream_event" => {
                if let Some(t) = v["event"]["delta"]["text"].as_str() {
                    report(t);
                }
                if let Some(name) = v["event"]["content_block"]["name"].as_str() {
                    report(&format!("\n› {name}\n"));
                }
            }
            "result" => {
                if let Some(t) = v["result"].as_str() {
                    result = t.into();
                }
            }
            "item.started" => {
                if let Some(kind) = v["item"]["type"].as_str() {
                    if kind != "reasoning" {
                        report(&format!("› {kind}\n"));
                    }
                }
            }
            "item.completed" if v["item"]["type"] == "agent_message" => {
                if let Some(t) = v["item"]["text"].as_str() {
                    report(t);
                    result = t.into();
                }
            }
            "error" => {
                if let Some(t) = v["message"].as_str() {
                    report(t);
                }
            }
            _ => {}
        }
    }
    Ok(result)
}

// Closing the job stops descendants of Windows CLI wrappers on cancellation.
#[cfg(windows)]
pub mod process_tree {
    use windows_sys::Win32::{Foundation::CloseHandle, System::JobObjects::*};
    pub struct Job(usize);
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0 as _);
            }
        }
    }
    pub fn attach(child: &tokio::process::Child) -> std::io::Result<Job> {
        let process = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("Missing process handle"))?;
        // SAFETY: both handles stay owned during assignment. The limit struct has
        // a valid all-zero default and is passed with its exact Win32 layout.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Job(handle as usize);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&info) as u32,
            ) == 0
                || AssignProcessToJobObject(handle, process as _) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }
}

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
