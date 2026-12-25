//! Port of `coding_agent_cli/_drivers/__init__.py`: the built-in backend drivers.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod common;
pub mod pi;

use std::sync::Arc;

use crate::driver::CliDriver;
#[cfg(test)]
use crate::driver::{Facts, Parser, ReadBack};
#[cfg(test)]
use crate::events::{Event, Stream};

/// The built-in drivers as `(name, driver)` pairs.
pub fn builtin_drivers() -> Vec<(&'static str, Arc<dyn CliDriver>)> {
    vec![
        ("agy", Arc::new(agy::AgyDriver)),
        ("claude", Arc::new(claude::ClaudeDriver)),
        ("codex", Arc::new(codex::CodexDriver)),
        ("pi", Arc::new(pi::PiDriver)),
    ]
}

/// Replay one file of `server/tests/fixtures/usage` through a parser, as the Python library does:
/// a line that decodes to a JSON object goes to `feed_json`, any other line to `feed_text`.
#[cfg(test)]
pub(crate) fn replay_usage_fixture(name: &str, parser: &mut dyn Parser) -> (Vec<Event>, Facts) {
    let path = crate::transport::test_support::fixtures()
        .join("usage")
        .join(format!("{name}.jsonl"));
    let text = std::fs::read_to_string(path)
        .expect("usage fixture")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut events = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let produced = match serde_json::from_str::<serde_json::Value>(line) {
            Ok(serde_json::Value::Object(object)) => parser.feed_json(&object),
            _ => parser.feed_text(line, Stream::Stdout),
        };
        events.extend(produced.expect("the parser accepts the fixture line"));
    }
    let facts = parser
        .finish(&ReadBack::default())
        .expect("the parser finishes");
    (events, facts)
}

/// Tests that run the built-in drivers against the fake CLI of `server/tests/fixtures/fake_cli`.
///
/// The expected values of `CASES` and `LAUNCH_CASES` come from the Python library `coding_agent_cli`
/// 0.3.0: a script ran each case there and wrote the result, the events, the argv, and the stdin.
/// A case that ends a run by force (timeout, cancel, idle timeout) is `loose`: the return code and the
/// warnings are not compared, because the Python cleanup deadline fires on this Windows setup.
#[cfg(test)]
mod boundary_tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{Value, json};
    use tokio::task::JoinSet;

    use crate::api::{self, check_with};
    use crate::driver::{RunOptions, event_sink};
    use crate::events::result_json;
    use crate::registry::DriverRegistry;
    use crate::transport::CancelToken;
    use crate::transport::test_support::{
        TempDir, fake_cli, install_launcher, process_alive, wait_until,
    };
    use crate::types::Request;

    const CASES: &str = r####"[{"id":"success-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":3,"entity_id":"t1","kind":"tool.started"},{"session_id":"s-1","sequence":4,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":7,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"argv-policy-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"model":"m1","reasoning":"high","system_prompt":"sp","args":["--user-flag"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":3,"entity_id":"t1","kind":"tool.started"},{"session_id":"s-1","sequence":4,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":7,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages","--model","m1","--effort","high","--system-prompt","sp","--user-flag"],"stdin":"PROMPT"}},{"id":"argv-resume-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"session_id":"sess"},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":3,"entity_id":"t1","kind":"tool.started"},{"session_id":"s-1","sequence":4,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":7,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages","--resume","sess"],"stdin":"PROMPT"}},{"id":"missing_cli-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"missing","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"missing_cli","message":"executable 'refract-no-such-cli' was not found"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"bad_cwd-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"missing","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"bad_cwd","message":"cwd is not an existing directory"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"auth-exit0-claude","backend":"claude","config":{"lines":["{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Invalid API key · Please run /login\",\"session_id\":\"s-1\",\"api_error_status\":401}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":"s-1","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"auth","message":"Invalid API key · Please run /login"},"warnings":[]},"events":[{"session_id":"s-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"auth-exit1-claude","backend":"claude","config":{"lines":["{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Invalid API key · Please run /login\",\"session_id\":\"s-1\",\"api_error_status\":401}"],"exit_code":1,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":"s-1","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"auth","message":"Invalid API key · Please run /login"},"warnings":[]},"events":[{"session_id":"s-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"nonzero-claude","backend":"claude","config":{"lines":["boom"],"exit_code":3,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":3,"error":{"code":"execution_error","message":"command exited with status 3"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"empty-claude","backend":"claude","config":{"lines":[],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"no_output","message":"the CLI produced no assistant text"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"timeout-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{"timeout_s":4},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"timeout","message":"run timed out"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":3,"entity_id":"t1","kind":"tool.started"},{"session_id":"s-1","sequence":4,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":7,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"},"loose":true},{"id":"cancel-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":"assistant.text.delta","expect":{"result":{"outcome":"cancelled","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"cancelled","message":"run cancelled"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":3,"entity_id":"t1","kind":"tool.started"},{"session_id":"s-1","sequence":4,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":7,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"},"loose":true},{"id":"reserved-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"args":["--"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"invalid_args","message":"args cannot contain the reserved '--' token"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"success-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"th-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"th-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":"m1","kind":"assistant.message.started"},{"text":"Final","sequence":3,"entity_id":"m1","kind":"assistant.text.delta"},{"sequence":4,"entity_id":"m1","kind":"assistant.message.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}},{"id":"argv-policy-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"model":"m1","reasoning":"high","args":["--user-flag"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"th-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"th-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":"m1","kind":"assistant.message.started"},{"text":"Final","sequence":3,"entity_id":"m1","kind":"assistant.text.delta"},{"sequence":4,"entity_id":"m1","kind":"assistant.message.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","--model","m1","-c","model_reasoning_effort=\"high\"","--user-flag","-"],"stdin":"PROMPT"}},{"id":"argv-resume-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"session_id":"sess"},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"th-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"th-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":"m1","kind":"assistant.message.started"},{"text":"Final","sequence":3,"entity_id":"m1","kind":"assistant.text.delta"},{"sequence":4,"entity_id":"m1","kind":"assistant.message.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","resume","sess","-"],"stdin":"PROMPT"}},{"id":"missing_cli-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"missing","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"missing_cli","message":"executable 'refract-no-such-cli' was not found"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"bad_cwd-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"missing","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"bad_cwd","message":"cwd is not an existing directory"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"auth-exit0-codex","backend":"codex","config":{"lines":["ERROR: Not logged in. Run `codex login`"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"auth","message":"ERROR: Not logged in. Run `codex login`"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}},{"id":"auth-exit1-codex","backend":"codex","config":{"lines":["ERROR: Not logged in. Run `codex login`"],"exit_code":1,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"auth","message":"ERROR: Not logged in. Run `codex login`"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}},{"id":"nonzero-codex","backend":"codex","config":{"lines":["boom"],"exit_code":3,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":3,"error":{"code":"execution_error","message":"command exited with status 3\nboom"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}},{"id":"empty-codex","backend":"codex","config":{"lines":[],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"no_output","message":"the CLI produced no assistant text"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}},{"id":"timeout-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{"timeout_s":4},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"Final","session_id":"th-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"timeout","message":"run timed out"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"session_id":"th-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":"m1","kind":"assistant.message.started"},{"text":"Final","sequence":3,"entity_id":"m1","kind":"assistant.text.delta"},{"sequence":4,"entity_id":"m1","kind":"assistant.message.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"},"loose":true},{"id":"cancel-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":"assistant.text.delta","expect":{"result":{"outcome":"cancelled","text":"Final","session_id":"th-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"cancelled","message":"run cancelled"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"session_id":"th-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"sequence":2,"entity_id":"m1","kind":"assistant.message.started"},{"text":"Final","sequence":3,"entity_id":"m1","kind":"assistant.text.delta"},{"sequence":4,"entity_id":"m1","kind":"assistant.message.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"},"loose":true},{"id":"reserved-codex","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"args":["--"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"invalid_args","message":"args cannot contain the reserved '--' token"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"success-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"pi-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"pi-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"text":"Final","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"grep","activity":"tool_call","input":{},"sequence":3,"entity_id":"p1","kind":"tool.started"},{"tool":"","status":"completed","output":"r","sequence":4,"entity_id":"p1","kind":"tool.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"}},{"id":"argv-policy-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"model":"m1","reasoning":"high","system_prompt":"sp","args":["--user-flag"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"pi-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"pi-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"text":"Final","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"grep","activity":"tool_call","input":{},"sequence":3,"entity_id":"p1","kind":"tool.started"},{"tool":"","status":"completed","output":"r","sequence":4,"entity_id":"p1","kind":"tool.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json","--model","m1","--thinking","high","--system-prompt","sp","--user-flag"],"stdin":"PROMPT"}},{"id":"argv-resume-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"session_id":"sess"},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"pi-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"session_id":"pi-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"text":"Final","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"grep","activity":"tool_call","input":{},"sequence":3,"entity_id":"p1","kind":"tool.started"},{"tool":"","status":"completed","output":"r","sequence":4,"entity_id":"p1","kind":"tool.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json","--session","sess"],"stdin":"PROMPT"}},{"id":"missing_cli-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"missing","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"missing_cli","message":"executable 'refract-no-such-cli' was not found"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"bad_cwd-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"missing","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"bad_cwd","message":"cwd is not an existing directory"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"auth-exit0-pi","backend":"pi","config":{"lines":["Error: No API key found for anthropic. Use /login"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"auth","message":"Error: No API key found for anthropic. Use /login"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"}},{"id":"auth-exit1-pi","backend":"pi","config":{"lines":["Error: No API key found for anthropic. Use /login"],"exit_code":1,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"auth","message":"Error: No API key found for anthropic. Use /login"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"}},{"id":"nonzero-pi","backend":"pi","config":{"lines":["boom"],"exit_code":3,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":3,"error":{"code":"execution_error","message":"command exited with status 3\nboom"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"}},{"id":"empty-pi","backend":"pi","config":{"lines":[],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"no_output","message":"the CLI produced no assistant text"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"}},{"id":"timeout-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{"timeout_s":4},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"Final","session_id":"pi-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"timeout","message":"run timed out"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"session_id":"pi-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"text":"Final","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"grep","activity":"tool_call","input":{},"sequence":3,"entity_id":"p1","kind":"tool.started"},{"tool":"","status":"completed","output":"r","sequence":4,"entity_id":"p1","kind":"tool.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"},"loose":true},{"id":"cancel-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":"assistant.text.delta","expect":{"result":{"outcome":"cancelled","text":"Final","session_id":"pi-1","model":null,"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"cancelled","message":"run cancelled"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"session_id":"pi-1","sequence":1,"entity_id":null,"kind":"session.identified"},{"text":"Final","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"tool":"grep","activity":"tool_call","input":{},"sequence":3,"entity_id":"p1","kind":"tool.started"},{"tool":"","status":"completed","output":"r","sequence":4,"entity_id":"p1","kind":"tool.completed"},{"usage":{"input":3,"output":4,"cache_read":null,"cache_write":null,"context_used":7,"context_window":null},"sequence":5,"entity_id":null,"kind":"usage.updated"},{"sequence":6,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--mode","json"],"stdin":"PROMPT"},"loose":true},{"id":"reserved-pi","backend":"pi","config":{"lines":["{\"type\":\"session\",\"id\":\"pi-1\"}","{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"Final\"}}","{\"type\":\"tool_execution_start\",\"toolCallId\":\"p1\",\"toolName\":\"grep\",\"args\":{}}","{\"type\":\"tool_execution_end\",\"toolCallId\":\"p1\",\"isError\":false,\"result\":\"r\"}","{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Final\"}],\"usage\":{\"input\":3,\"output\":4}}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"args":["--"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"invalid_args","message":"args cannot contain the reserved '--' token"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"success-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"argv-policy-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{"model":"m1","reasoning":"high","args":["--user-flag"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--model","m1","--effort","high","--user-flag","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"argv-resume-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{"session_id":"sess"},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--conversation","sess","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"missing_cli-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"missing","cancel_on_kind":null,"expect":{"result":{"outcome":"agent_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"missing_cli","message":"executable 'refract-no-such-cli' was not found"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"bad_cwd-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"missing","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"bad_cwd","message":"cwd is not an existing directory"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"auth-exit0-agy","backend":"agy","config":{"lines":["Error: not logged in, authentication failed"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Error: not logged in, authentication failed","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Error: not logged in, authentication failed","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"auth-exit1-agy","backend":"agy","config":{"lines":["Error: not logged in, authentication failed"],"exit_code":1,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"Error: not logged in, authentication failed","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"execution_error","message":"command exited with status 1"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Error: not logged in, authentication failed","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"nonzero-agy","backend":"agy","config":{"lines":["boom"],"exit_code":3,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"boom","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":3,"error":{"code":"execution_error","message":"command exited with status 3"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"boom","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"empty-agy","backend":"agy","config":{"lines":[],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":{"code":"no_output","message":"the CLI produced no assistant text"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"}},{"id":"timeout-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{"timeout_s":4},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"Final","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"timeout","message":"run timed out"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"},"loose":true},{"id":"cancel-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":"assistant.text.delta","expect":{"result":{"outcome":"cancelled","text":"Final","session_id":"12345678-1234-1234-1234-123456789abc","model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"cancelled","message":"run cancelled"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"sequence":1,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":2,"entity_id":null,"kind":"assistant.text.delta"},{"sequence":3,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":4,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["--output-format","stream-json","--input-format","stream-json","--log-file","<tmp>","--new-project","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"},"loose":true},{"id":"reserved-agy","backend":"agy","config":{"lines":["{\"event\":\"step_update\",\"step_update\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"Hi\"}}","{\"event\":\"result\",\"result\":{\"conversation_id\":\"12345678-1234-1234-1234-123456789abc\",\"status\":\"SUCCESS\",\"response\":\"Final\"}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":"Created conversation 12345678-1234-1234-1234-123456789abc"},"request":{"args":["--"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"invalid_args","message":"args cannot contain the reserved '--' token"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"codex-cd-rejected","backend":"codex","config":{"lines":["{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}","{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"id\":\"m1\",\"text\":\"Final\"}}","{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"args":["--cd","/elsewhere"]},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"request_fatal","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":null,"error":{"code":"invalid_args","message":"args cannot set the working directory ('--cd'); use Request.cwd"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":false,"argv":null,"stdin":null}},{"id":"raw-events-claude","backend":"claude","config":{"lines":["{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"},\"index\":0}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}}}","{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_stop\",\"index\":1}}","{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Read\",\"input\":{\"p\":\"x\"}}]}}","{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Final\",\"session_id\":\"s-1\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}"],"exit_code":0,"sleep_s":0,"stderr_lines":[],"log_text":null},"request":{"raw_events":true},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"success","text":"Final","session_id":"s-1","model":null,"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":0,"error":null,"warnings":[]},"events":[{"stream":"stdout","data":{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"},"index":0}},"sequence":1,"entity_id":null,"kind":"raw"},{"sequence":2,"entity_id":null,"kind":"assistant.message.started"},{"text":"Hi","sequence":3,"entity_id":null,"kind":"assistant.text.delta"},{"stream":"stdout","data":{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","id":"t1","name":"Read","input":{"p":"x"}}}},"sequence":4,"entity_id":null,"kind":"raw"},{"stream":"stdout","data":{"type":"stream_event","event":{"type":"content_block_stop","index":1}},"sequence":5,"entity_id":null,"kind":"raw"},{"stream":"stdout","data":{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"p":"x"}}]}},"sequence":6,"entity_id":null,"kind":"raw"},{"tool":"Read","activity":"tool_call","input":{"p":"x"},"sequence":7,"entity_id":"t1","kind":"tool.started"},{"stream":"stdout","data":{"type":"result","subtype":"success","is_error":false,"result":"Final","session_id":"s-1","usage":{"input_tokens":3,"output_tokens":4}},"sequence":8,"entity_id":null,"kind":"raw"},{"session_id":"s-1","sequence":9,"entity_id":null,"kind":"session.identified"},{"usage":{"input":3,"output":4,"cache_read":0,"cache_write":0,"context_used":null,"context_window":null},"sequence":10,"entity_id":null,"kind":"usage.updated"},{"sequence":11,"entity_id":null,"kind":"assistant.message.completed"},{"sequence":12,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"}},{"id":"idle-timeout-claude","backend":"claude","config":{"lines":[],"exit_code":0,"sleep_s":12,"stderr_lines":[],"log_text":null},"request":{"idle_timeout_s":3},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":1,"error":{"code":"idle_timeout","message":"run idle-timed out"},"warnings":[{"code":"cleanup_incomplete","message":"process cleanup did not complete before deadline"}]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["-p","--output-format","stream-json","--verbose","--include-partial-messages"],"stdin":"PROMPT"},"loose":true},{"id":"stderr-nonzero-codex","backend":"codex","config":{"lines":[],"exit_code":2,"sleep_s":0,"stderr_lines":["fatal: boom"],"log_text":null},"request":{},"cwd":"ok","executable":"launcher","cancel_on_kind":null,"expect":{"result":{"outcome":"retryable","text":"","session_id":null,"model":null,"usage":{"input":null,"output":null,"cache_read":null,"cache_write":null,"context_used":null,"context_window":null},"cost_usd":null,"num_turns":null,"stop_reason":null,"returncode":2,"error":{"code":"execution_error","message":"command exited with status 2\nfatal: boom"},"warnings":[]},"events":[{"sequence":1,"entity_id":null,"kind":"run.completed"}],"spawned":true,"argv":["exec","--json","-"],"stdin":"PROMPT"}}]"####;

    const LAUNCH_CASES: &str = r####"[{"driver":"codex","request":{"args":["--cd=/x"]},"error":{"code":"invalid_args","message":"args cannot set the working directory ('--cd=/x'); use Request.cwd"}},{"driver":"codex","request":{"args":["-Cx"]},"error":{"code":"invalid_args","message":"args cannot set the working directory ('-Cx'); use Request.cwd"}},{"driver":"codex","request":{"args":["--cd","/elsewhere"]},"error":{"code":"invalid_args","message":"args cannot set the working directory ('--cd'); use Request.cwd"}},{"driver":"agy","request":{"args":["--cd","x"]},"argv":["EXE","--output-format","stream-json","--input-format","stream-json","--log-file","TMPDIR/agy.log","--new-project","--cd","x","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n","read_back":["<tmp>/agy.log"]},{"driver":"pi","request":{"args":["--skill=x"]},"argv":["EXE","--mode","json","--skill=x"],"stdin":"PROMPT","read_back":[]},{"driver":"codex","request":{"args":["--"]},"argv":["EXE","exec","--json","--","-"],"stdin":"PROMPT","read_back":[]},{"driver":"claude","request":{"args":["a\u0000"]},"argv":["EXE","-p","--output-format","stream-json","--verbose","--include-partial-messages","a\u0000"],"stdin":"PROMPT","read_back":[]},{"driver":"claude","request":{"model":"m","args":["--model","user"]},"error":{"code":"invalid_args","message":"args flag '--model' conflicts with the model option"}},{"driver":"claude","request":{"args":["--model","user"]},"argv":["EXE","-p","--output-format","stream-json","--verbose","--include-partial-messages","--model","user"],"stdin":"PROMPT","read_back":[]},{"driver":"claude","request":{"args":["--output-format","json"]},"error":{"code":"invalid_args","message":"args cannot override the driver-owned flag '--output-format'"}},{"driver":"codex","request":{"reasoning":"high","args":["-c","web_search=live"]},"argv":["EXE","exec","--json","-c","model_reasoning_effort=\"high\"","-c","web_search=live","-"],"stdin":"PROMPT","read_back":[]},{"driver":"codex","request":{"reasoning":"high"},"argv":["EXE","exec","--json","-c","model_reasoning_effort=\"high\"","-"],"stdin":"PROMPT","read_back":[]},{"driver":"codex","request":{"model":"m\"1\\x"},"argv":["EXE","exec","--json","--model","m\"1/x","-"],"stdin":"PROMPT","read_back":[]},{"driver":"codex","request":{"system_prompt":"s"},"error":{"code":"unsupported_option","message":"driver 'codex' does not support system_prompt"}},{"driver":"agy","request":{"system_prompt":"s"},"error":{"code":"unsupported_option","message":"driver 'agy' does not support system_prompt"}},{"driver":"agy","request":{"reasoning":"high"},"argv":["EXE","--output-format","stream-json","--input-format","stream-json","--log-file","TMPDIR/agy.log","--new-project","--effort","high","--print="],"stdin":"{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n","read_back":["<tmp>/agy.log"]},{"driver":"pi","request":{"system_prompt":"s","model":"m"},"argv":["EXE","--mode","json","--model","m","--system-prompt","s"],"stdin":"PROMPT","read_back":[]},{"driver":"agy","request":{"args":["--print"]},"error":{"code":"invalid_args","message":"args cannot override the driver-owned flag '--print'"}},{"driver":"pi","request":{"args":["--approve"]},"argv":["EXE","--mode","json","--approve"],"stdin":"PROMPT","read_back":[]},{"driver":"codex","request":{"args":["--json"]},"error":{"code":"invalid_args","message":"args cannot override the driver-owned flag '--json'"}}]"####;

    fn slashes(text: &str) -> String {
        text.replace('\\', "/")
    }

    fn without_duration(mut result: Value) -> Value {
        result
            .as_object_mut()
            .expect("a result object")
            .remove("duration_s");
        result
    }

    fn loosen(value: &mut Value) {
        let object = value.as_object_mut().expect("an object");
        object.remove("returncode");
        object.remove("warnings");
    }

    fn string_list(value: &Value) -> Vec<String> {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Install the fake CLI for `case` and return the launcher path and the record path.
    fn install(dir: &TempDir, case: &Value) -> (String, std::path::PathBuf) {
        let backend = case["backend"].as_str().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let record = dir.path().join("record.json");
        let mut config = case["config"].clone();
        config["name"] = json!(backend);
        config["record"] = json!(record.to_string_lossy());
        let config_path = dir.path().join("cfg.json");
        std::fs::write(&config_path, config.to_string()).unwrap();
        let launcher = install_launcher(
            &bin,
            backend,
            &fake_cli("fake_cli"),
            &[config_path.to_string_lossy().into_owned()],
        );
        (launcher.to_string_lossy().into_owned(), record)
    }

    fn build_request(case: &Value, work: &Path, launcher: &str) -> Request {
        let backend = case["backend"].as_str().unwrap();
        let fields = &case["request"];
        let mut request = Request::new(backend, "PROMPT", work);
        request.executable = Some(if case["executable"] == "launcher" {
            launcher.to_string()
        } else {
            "refract-no-such-cli".into()
        });
        request.session_id = fields["session_id"].as_str().map(str::to_string);
        request.model = fields["model"].as_str().map(str::to_string);
        request.reasoning = fields["reasoning"].as_str().map(str::to_string);
        request.system_prompt = fields["system_prompt"].as_str().map(str::to_string);
        request.args = string_list(&fields["args"]);
        request.timeout_s = fields["timeout_s"].as_f64();
        request.idle_timeout_s = fields["idle_timeout_s"].as_f64();
        request.raw_events = fields["raw_events"].as_bool().unwrap_or(false);
        request
    }

    /// Run one case and return the value that has the shape of the expected value.
    async fn run_case(case: Value) -> (String, Value) {
        let id = case["id"].as_str().unwrap().to_string();
        let dir = TempDir::new();
        let work = dir.path().join("work");
        if case["cwd"] == "ok" {
            std::fs::create_dir_all(&work).unwrap();
        }
        let (launcher, record) = install(&dir, &case);
        let request = build_request(&case, &work, &launcher);

        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let spawned = Arc::new(AtomicBool::new(false));
        let cancel = CancelToken::new();
        let cancel_on = case["cancel_on_kind"].as_str().map(str::to_string);
        let fired = Arc::new(AtomicBool::new(false));
        let sink = {
            let events = events.clone();
            let cancel = cancel.clone();
            event_sink(move |event| {
                if cancel_on.as_deref() == Some(event.kind()) && !fired.swap(true, Ordering::SeqCst)
                {
                    let cancel = cancel.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        cancel.cancel();
                    });
                }
                events.lock().unwrap().push(event.to_json());
            })
        };
        let on_spawn = {
            let spawned = spawned.clone();
            Box::new(
                move |_pid: u32| -> crate::transport::BoxFuture<'static, ()> {
                    Box::pin(async move { spawned.store(true, Ordering::SeqCst) })
                },
            )
        };
        let options = RunOptions {
            on_event: Some(sink),
            cancel: Some(cancel),
            on_spawn: Some(on_spawn),
        };
        let raw = api::run_with(request, options, None)
            .await
            .expect("a built-in driver");
        let result = without_duration(result_json(&raw));

        let mut events = events.lock().unwrap().clone();
        let last = events.last_mut().expect("run.completed");
        assert_eq!(last["kind"], "run.completed", "{id}");
        let completed = without_duration(last["result"].clone());
        last.as_object_mut().unwrap().remove("result");
        assert_eq!(
            completed, result,
            "{id}: the completion event holds the returned result"
        );

        let (mut argv, mut stdin) = (Value::Null, Value::Null);
        if let Ok(text) = std::fs::read_to_string(&record) {
            let recorded: Value = serde_json::from_str(&text).unwrap();
            let work_text = work.to_string_lossy().into_owned();
            let masked: Vec<Value> = recorded["argv"]
                .as_array()
                .unwrap()
                .iter()
                .skip(1)
                .map(|arg| {
                    let arg = arg.as_str().unwrap();
                    json!(if arg == work_text {
                        "<cwd>"
                    } else if arg.contains("coding-agent-cli-") {
                        "<tmp>"
                    } else {
                        arg
                    })
                })
                .collect();
            argv = Value::Array(masked);
            stdin = recorded["stdin"].clone();
        }
        let mut actual = json!({
            "result": result,
            "events": events,
            "spawned": spawned.load(Ordering::SeqCst),
            "argv": argv,
            "stdin": stdin,
        });
        if case["loose"] == true {
            loosen(&mut actual["result"]);
        }
        (id, actual)
    }

    /// Run every case whose id starts with one of `prefixes`, all at once, and compare each with Python.
    async fn check_cases(prefixes: &[&str]) {
        let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
        let mut set = JoinSet::new();
        let mut expected = std::collections::HashMap::new();
        for case in cases {
            let id = case["id"].as_str().unwrap().to_string();
            if !prefixes.iter().any(|prefix| id.starts_with(prefix)) {
                continue;
            }
            let mut want = case["expect"].clone();
            if case["loose"] == true {
                loosen(&mut want["result"]);
            }
            expected.insert(id, want);
            set.spawn(run_case(case));
        }
        assert!(!expected.is_empty(), "no case for {prefixes:?}");
        while let Some(done) = set.join_next().await {
            let (id, actual) = done.unwrap();
            assert_eq!(actual, expected[&id], "case {id}");
        }
    }

    #[tokio::test]
    async fn success_argv_and_stream_events_match_the_python_library() {
        check_cases(&["success-", "argv-", "raw-events-"]).await;
    }

    #[tokio::test]
    async fn rejections_and_failures_classify_like_the_python_library() {
        check_cases(&[
            "missing_cli-",
            "bad_cwd-",
            "auth-",
            "nonzero-",
            "empty-",
            "reserved-",
            "codex-cd-",
            "stderr-",
        ])
        .await;
    }

    #[tokio::test]
    async fn a_wall_clock_timeout_classifies_like_the_python_library() {
        check_cases(&["timeout-"]).await;
    }

    #[tokio::test]
    async fn an_idle_timeout_classifies_like_the_python_library() {
        check_cases(&["idle-timeout-"]).await;
    }

    #[tokio::test]
    async fn a_cancel_during_a_run_classifies_like_the_python_library() {
        check_cases(&["cancel-"]).await;
    }

    #[test]
    fn launch_builds_the_python_argv_stdin_and_errors() {
        let registry = DriverRegistry::new();
        let dir = TempDir::new();
        let cases: Vec<Value> = serde_json::from_str(LAUNCH_CASES).unwrap();
        for case in cases {
            let driver = registry.get(case["driver"].as_str().unwrap()).unwrap();
            let fields = &case["request"];
            let mut request = Request::new(case["driver"].as_str().unwrap(), "PROMPT", dir.path());
            request.model = fields["model"].as_str().map(str::to_string);
            request.reasoning = fields["reasoning"].as_str().map(str::to_string);
            request.system_prompt = fields["system_prompt"].as_str().map(str::to_string);
            request.args = string_list(&fields["args"]);
            let actual = match driver.launch(&request, Path::new("EXE"), Path::new("TMPDIR")) {
                Ok(launch) => json!({
                    "driver": case["driver"],
                    "request": case["request"],
                    "argv": launch.argv.iter().map(|arg| slashes(arg)).collect::<Vec<_>>(),
                    "stdin": launch.stdin.map(|bytes| String::from_utf8(bytes).unwrap()),
                    "read_back": launch
                        .read_back
                        .iter()
                        .map(|path| slashes(&path.to_string_lossy()).replace("TMPDIR", "<tmp>"))
                        .collect::<Vec<_>>(),
                }),
                Err(error) => json!({
                    "driver": case["driver"],
                    "request": case["request"],
                    "error": {"code": error.code.as_str(), "message": error.message},
                }),
            };
            assert_eq!(actual, case, "launch case {}", case["request"]);
        }
    }

    fn one_case(backend: &str, lines: Vec<String>, sleep_s: f64) -> Value {
        json!({
            "id": "extra",
            "backend": backend,
            "config": {"lines": lines, "exit_code": 0, "sleep_s": sleep_s, "stderr_lines": [], "log_text": null},
            "request": {},
            "cwd": "ok",
            "executable": "launcher",
            "cancel_on_kind": null,
        })
    }

    #[tokio::test]
    async fn a_slow_reader_gets_every_event_in_order_through_the_bounded_queue() {
        let lines: Vec<String> = (0..700)
            .map(|index| {
                json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": format!("w{index} ")}}})
                .to_string()
            })
            .collect();
        let case = one_case("claude", lines, 0.0);
        let dir = TempDir::new();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (launcher, _record) = install(&dir, &case);
        let mut events = api::stream(build_request(&case, &work, &launcher), None);
        let mut seen = Vec::new();
        while let Some(event) = events.next().await.unwrap() {
            if seen.len() % 100 == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            seen.push(event);
        }
        // message started, 700 text deltas, message completed, run completed
        assert_eq!(seen.len(), 703);
        let sequences: Vec<u64> = seen.iter().map(|event| event.sequence()).collect();
        assert_eq!(sequences, (1..=703).collect::<Vec<u64>>());
        let crate::events::Event::RunCompleted { result, .. } = seen.last().unwrap() else {
            panic!("last event")
        };
        assert_eq!(
            result.text,
            (0..700)
                .map(|index| format!("w{index} "))
                .collect::<String>()
        );
    }

    #[tokio::test]
    async fn closing_a_stream_kills_the_process_tree_and_ends_the_run() {
        let line =
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hi"}}})
            .to_string();
        let case = one_case("claude", vec![line], 12.0);
        let dir = TempDir::new();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (launcher, _record) = install(&dir, &case);
        let pid = Arc::new(AtomicU32::new(0));
        let on_spawn = {
            let pid = pid.clone();
            Box::new(
                move |value: u32| -> crate::transport::BoxFuture<'static, ()> {
                    Box::pin(async move { pid.store(value, Ordering::SeqCst) })
                },
            )
        };
        let mut events =
            api::stream(build_request(&case, &work, &launcher), None).with_on_spawn(on_spawn);
        let first = events.next().await.unwrap().expect("an event");
        assert_eq!(first.kind(), "assistant.message.started");
        let spawned = pid.load(Ordering::SeqCst);
        assert!(spawned > 0 && process_alive(spawned));
        events.close().await;
        assert!(events.next().await.unwrap().is_none());
        assert!(
            wait_until(Duration::from_secs(10), || !process_alive(spawned)),
            "the process must be gone"
        );
    }

    #[tokio::test]
    async fn check_reads_the_version_and_caches_a_success_until_refresh() {
        let dir = TempDir::new();
        let mut case = one_case("claude", vec!["fake-cli 1.2.3".into()], 0.0);
        let (launcher, _record) = install(&dir, &case);
        let config_path = dir.path().join("cfg.json");
        let registry = DriverRegistry::new();

        let first = check_with("claude", Some(&launcher), None, true, Some(&registry)).await;
        assert!(first.available);
        assert_eq!(first.version.as_deref(), Some("fake-cli 1.2.3"));
        assert_eq!(first.structured_streaming, Some(true));
        assert!(first.executable.is_some_and(|path| path.is_absolute()));

        // The same executable now fails, but the cached success stands until a refresh.
        case["config"]["exit_code"] = json!(1);
        let mut config = case["config"].clone();
        config["name"] = json!("claude");
        std::fs::write(&config_path, config.to_string()).unwrap();
        let cached = check_with("claude", Some(&launcher), None, false, Some(&registry)).await;
        assert!(cached.available);
        let refreshed = check_with("claude", Some(&launcher), None, true, Some(&registry)).await;
        assert!(!refreshed.available);
        assert_eq!(refreshed.structured_streaming, None);
    }
}
