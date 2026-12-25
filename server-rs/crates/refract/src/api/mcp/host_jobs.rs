//! Port of `server/src/refract/api/mcp/host_jobs.py`: the `open_host_job` and `close_host_job` tools.

use serde_json::{Map, Value, json};

use crate::api::mcp::responses::{ToolResult, render_payload};
use crate::api::mcp::tools::{ToolContext, job_payload, opt_i64, str_arg};

pub async fn open_host_job(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let job = runtime
        .open_host_job(
            str_arg(&args, "path"),
            str_arg(&args, "session"),
            opt_i64(&args, "phase").unwrap_or(0),
            str_arg(&args, "agent"),
            str_arg(&args, "model"),
            str_arg(&args, "prompt"),
        )
        .await?;
    let next_action = format!(
        "Use job ID {} with close_host_job when the sub-agent ends; do not open the same job again.",
        job.id
    );
    Ok(render_payload(
        &json!({"job": job_payload(runtime, &job).await?}),
        Some(("Host job open", &job.id, &next_action)),
        false,
    )?)
}

pub async fn close_host_job(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let job = runtime
        .close_host_job(
            str_arg(&args, "job_id"),
            str_arg(&args, "state"),
            str_arg(&args, "result"),
            str_arg(&args, "error"),
        )
        .await?;
    let next_action = format!(
        "Inspect job {} with wait and timeout_s=0; the close was applied and must not be repeated.",
        job.id
    );
    Ok(render_payload(
        &json!({"job": job_payload(runtime, &job).await?}),
        Some(("Host job close", &job.id, &next_action)),
        false,
    )?)
}
