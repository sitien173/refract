"""Coordinator host job tools: open_host_job and close_host_job."""

from __future__ import annotations

from typing import Annotated, Literal

from mcp.server.mcpserver import Context
from pydantic import Field

from refract.api.mcp.responses import _render_payload
from refract.api.mcp.tools import _annotations, _job_payload, _logged_request, _runtime, _tool

_OPEN_DESCRIPTION = (
    "Open a running job record for a host sub-agent in the project that contains path. session is the slug of the "
    "plan board and phase is a phase of that board. agent is worker or review. model is the Agent tool alias, such as "
    "sonnet. prompt is the launch prompt. Returns {job}. Launch the sub-agent with the job ID, and call close_host_job "
    "when it ends."
)
_CLOSE_DESCRIPTION = (
    "Close a running host job as succeeded, failed, or cancelled. result is the sub-agent reply and error is the "
    "failure text. The tool revokes the job token and deletes its file. A job that is already closed, or that "
    "expired its lease, returns invalid_state. Returns {job}."
)


@_tool(
    title="Open Host Job",
    description=_OPEN_DESCRIPTION,
    annotations=_annotations("Open Host Job", read_only=False, destructive=False, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("open_host_job")
async def open_host_job(
    path: Annotated[str, Field(description="Absolute or home-relative project directory; inside Git, Refract uses the Git root.", min_length=1)],
    session: Annotated[str, Field(description="Slug of the plan board.", min_length=1)],
    phase: Annotated[int, Field(description="Phase number of the board.", ge=1)],
    agent: Annotated[Literal["worker", "review"], Field(description="worker or review.")],
    model: Annotated[str, Field(description="Agent tool model alias, such as sonnet.", min_length=1)],
    prompt: Annotated[str, Field(description="Launch prompt of the sub-agent.", min_length=1)],
    ctx: Context,
) -> str:
    runtime = _runtime(ctx)
    job = await runtime.open_host_job(path, session, phase, agent, model, prompt)
    return _render_payload(
        {"job": await _job_payload(runtime, job)},
        applied=("Host job open", job.id, "Use job ID {id} with close_host_job when the sub-agent ends; do not open the same job again."),
    )


@_tool(
    title="Close Host Job",
    description=_CLOSE_DESCRIPTION,
    annotations=_annotations("Close Host Job", read_only=False, destructive=True, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("close_host_job")
async def close_host_job(
    job_id: Annotated[str, Field(description="Job ID returned by open_host_job.", min_length=1)],
    state: Annotated[Literal["succeeded", "failed", "cancelled"], Field(description="Final state of the job.")],
    ctx: Context,
    result: Annotated[str, Field(description="Reply of the sub-agent.")] = "",
    error: Annotated[str, Field(description="Failure text for state failed or cancelled.")] = "",
) -> str:
    runtime = _runtime(ctx)
    job = await runtime.close_host_job(job_id, state, result, error)
    return _render_payload(
        {"job": await _job_payload(runtime, job)},
        applied=("Host job close", job.id, "Inspect job {id} with wait and timeout_s=0; the close was applied and must not be repeated."),
    )
