"""Session ask routes: the hook routes behind `ask_token` and the dashboard routes behind CSRF.

No route logs question text, message text, answers, or a token.
"""

from __future__ import annotations

import asyncio
import hmac
import json
import time
from typing import Any

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.actions import _drain_body
from refract.api.http.common import (
    MALFORMED_BODY,
    NOTHING_MODIFIED,
    DashboardState,
    api_error,
    api_json_response,
    api_runtime,
    check_csrf,
    check_same_origin_get,
    dashboard_route,
    loopback_route,
)
from refract.scheduling.session_asks import (
    SessionAsk,
    SessionAskClosed,
    SessionAskInvalid,
    SessionAskRegistry,
)

MAX_BODY_BYTES = 256 * 1024
WAIT_S = 25.0
_NO_CHANGE = "No session ask was changed."


def _unauthorized() -> Response:
    return api_error(
        "Unauthorized",
        401,
        code="unauthorized",
        unchanged=_NO_CHANGE,
        recovery="Read ask_token from daemon.json in the Refract home directory.",
    )


def _authorized(state: DashboardState, request: Request) -> bool:
    scheme, _, supplied = request.headers.get("authorization", "").partition(" ")
    expected = state.ask_token
    return bool(expected) and scheme.lower() == "bearer" and hmac.compare_digest(supplied.encode(), expected.encode())


def _invalid(message: str) -> Response:
    return api_error(message, 400, code="invalid_request", unchanged=_NO_CHANGE)


async def _read_object(request: Request) -> dict[str, Any] | Response:
    """Read a JSON object body of at most `MAX_BODY_BYTES`, without buffering more."""
    raw = bytearray()
    try:
        async for chunk in request.stream():
            raw += chunk
            if len(raw) > MAX_BODY_BYTES:
                return _invalid("Request body is too large")
    except Exception:  # noqa: BLE001 - HTTP body read boundary maps any failure to 400
        return _invalid(MALFORMED_BODY)
    try:
        body = json.loads(bytes(raw).decode("utf-8"))
    except Exception:  # noqa: BLE001 - HTTP JSON parse boundary maps any failure to 400
        return _invalid("Malformed JSON body")
    if not isinstance(body, dict):
        return _invalid("JSON body must be an object")
    return body


def _text(body: dict[str, Any], key: str) -> str | None:
    value = body.get(key)
    return value if isinstance(value, str) and value.strip() else None


def _prompt_id(body: dict[str, Any]) -> str | None | Response:
    """Return the optional `prompt_id`, or a 400 response when it is present and not a non-empty string."""
    if "prompt_id" not in body:
        return None
    value = body["prompt_id"]
    if not isinstance(value, str) or not value.strip():
        return _invalid("prompt_id must be a non-empty string")
    return value


def _valid_questions(value: Any) -> bool:
    if not isinstance(value, list) or not value:
        return False
    seen: set[str] = set()
    for item in value:
        if not isinstance(item, dict):
            return False
        text = item.get("question")
        options = item.get("options")
        if not isinstance(text, str) or not text.strip() or text in seen:
            return False
        if not isinstance(options, list) or not all(
            isinstance(option, dict) and isinstance(option.get("label"), str) for option in options
        ):
            return False
        seen.add(text)
    return True


def _registry(state: DashboardState) -> SessionAskRegistry | Response:
    runtime = api_runtime(state)
    return runtime if isinstance(runtime, Response) else runtime.session_asks


def _unknown() -> Response:
    return api_error("Session ask not found", 404, code="unknown_ask", unchanged=_NO_CHANGE)


def _item(registry: SessionAskRegistry, ask: SessionAsk) -> dict[str, Any]:
    return {
        "id": ask.id,
        "kind": ask.kind,
        "session_id": ask.session_id,
        "cwd": ask.cwd,
        "questions": ask.questions,
        "message": ask.message,
        **({"request_id": ask.request_id, "tool_name": ask.tool_name, "description": ask.description,
            "input_preview": ask.input_preview} if ask.kind == "permission" else {}),
        "created_at": registry.utc_iso(ask.created_at),
        "deadline_at": registry.utc_iso(ask.deadline),
    }


def _answer_value(question: dict[str, Any], entry: Any) -> str | Response:
    """Build the answer string of one question: labels joined with ", ", then the other text."""
    if not isinstance(entry, dict):
        return _invalid("Each answer must be an object with labels and other")
    labels, other = entry.get("labels", []), entry.get("other", "")
    if not isinstance(labels, list) or not all(isinstance(label, str) for label in labels):
        return _invalid("labels must be a list of strings")
    if not isinstance(other, str):
        return _invalid("other must be a string")
    if set(labels) - {str(option["label"]) for option in question["options"]}:
        return _invalid("Unknown label")
    if len(labels) > 1 and not question.get("multiSelect"):
        return _invalid("This question takes one label")
    other = other.strip()
    if not labels and not other:
        return _invalid("Give at least one label or other text")
    return ", ".join([*labels, *([other] if other else [])])


def session_ask_routes(state: DashboardState) -> list[Route]:
    channel_asks: dict[str, float] = {}

    def prune_channel_asks(registry: SessionAskRegistry) -> None:
        now = time.monotonic()
        for ask_id, created in list(channel_asks.items()):
            if now - created > 3600 or registry.get(ask_id) is None:
                channel_asks.pop(ask_id, None)

    async def create(request: Request) -> Response:
        if not _authorized(state, request):
            return _unauthorized()
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        body = await _read_object(request)
        if isinstance(body, Response):
            return body
        session_id, cwd = _text(body, "session_id"), body.get("cwd")
        if session_id is None or not isinstance(cwd, str):
            return _invalid("session_id must be a non-empty string and cwd a string")
        kind = body.get("kind")
        if kind == "question":
            if not _valid_questions(body.get("questions")):
                return _invalid("questions must be a non-empty list of questions with options")
            ask = registry.create_question(session_id=session_id, cwd=cwd, questions=body["questions"])
        elif kind == "reply":
            message = _text(body, "message")
            if message is None:
                return _invalid("message must be a non-empty string")
            prompt_id = _prompt_id(body)
            if isinstance(prompt_id, Response):
                return prompt_id
            ask = registry.create_reply(session_id=session_id, cwd=cwd, message=message, prompt_id=prompt_id)
            if body.get("channel") is True:
                prune_channel_asks(registry)
                if len(channel_asks) >= 4096:
                    channel_asks.pop(next(iter(channel_asks)))
                channel_asks[ask.id] = time.monotonic()
        elif kind == "permission":
            request_id, tool_name = _text(body, "request_id"), _text(body, "tool_name")
            description, input_preview = body.get("description"), body.get("input_preview")
            if request_id is None or tool_name is None or not isinstance(description, str) or not isinstance(input_preview, str):
                return _invalid("Invalid permission request")
            ask = registry.create_permission(
                session_id=session_id, cwd=cwd, request_id=request_id, tool_name=tool_name,
                description=description, input_preview=input_preview,
            )
            if body.get("channel") is True:
                prune_channel_asks(registry)
                if len(channel_asks) >= 4096:
                    channel_asks.pop(next(iter(channel_asks)))
                channel_asks[ask.id] = time.monotonic()
        else:
            return _invalid("kind must be question, reply or permission")
        return api_json_response({"id": ask.id, "deadline_s": round(ask.deadline - ask.created_at)})

    async def channel(request: Request) -> Response:
        if not _authorized(state, request):
            return _unauthorized()
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        body = await _read_object(request)
        if isinstance(body, Response):
            return body
        session_id = _text(body, "session_id")
        if session_id is None:
            return _invalid("session_id must be a non-empty string")
        deadline = time.monotonic() + WAIT_S
        while True:
            prune_channel_asks(registry)
            items = []
            for ask_id in list(channel_asks):
                ask = registry.get(ask_id)
                if ask is None or ask.session_id != session_id:
                    continue
                if ask.state == "open":
                    try:
                        ask = await registry.wait(ask_id, 0)
                    except KeyError:
                        continue
                if ask.state == "answered" and ask.source in {"dashboard", "telegram"}:
                    if ask.kind == "permission":
                        items.append({"ask_id": ask.id, "request_id": ask.request_id, "behavior": ask.verdict})
                    else:
                        items.append({"ask_id": ask.id, "reply": ask.reply, "source": ask.source})
                if ask.state != "open":
                    channel_asks.pop(ask_id, None)
            if items or time.monotonic() >= deadline:
                return api_json_response({"items": items})
            await asyncio.sleep(min(1.0, max(0.0, deadline - time.monotonic())))

    async def wait(request: Request) -> Response:
        if not _authorized(state, request):
            return _unauthorized()
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        try:
            ask = await registry.wait(request.path_params["ask_id"], WAIT_S)
        except KeyError:
            return _unknown()
        return api_json_response({"state": ask.state, "answers": ask.answers, "reply": ask.reply, "source": ask.source})

    async def close(request: Request) -> Response:
        if not _authorized(state, request):
            return _unauthorized()
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        body = await _read_object(request)
        if isinstance(body, Response):
            return body
        session_id = _text(body, "session_id")
        if session_id is None:
            return _invalid("session_id must be a non-empty string")
        prompt_id = _prompt_id(body)
        if isinstance(prompt_id, Response):
            return prompt_id
        return api_json_response({"closed": len(registry.close_session(session_id, prompt_id))})

    def listing(request: Request) -> Response:
        csrf_err = check_same_origin_get(request)
        if csrf_err is not None:
            return csrf_err
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        return api_json_response({"items": [_item(registry, ask) for ask in registry.open_asks()]})

    async def answer(request: Request) -> Response:
        csrf_err = check_csrf(request)
        if csrf_err is not None:
            await _drain_body(request)
            return csrf_err
        registry = _registry(state)
        if isinstance(registry, Response):
            return registry
        body = await _read_object(request)
        if isinstance(body, Response):
            return body
        ask = registry.get(request.path_params["ask_id"])
        if ask is None:
            return _unknown()
        try:
            if ask.state != "open":
                raise SessionAskClosed(ask.id)
            if ask.kind == "reply":
                reply = body.get("reply")
                if not isinstance(reply, str) or not reply.strip():
                    return _invalid("reply must be a non-empty string")
                done = registry.send_reply(ask.id, reply, "dashboard")
            elif ask.kind == "permission":
                verdict = body.get("verdict")
                if not isinstance(verdict, str):
                    return _invalid("verdict must be allow or deny")
                done = registry.resolve_permission(ask.id, verdict, "dashboard")
            else:
                given = body.get("answers")
                if not isinstance(given, dict):
                    return _invalid("answers must be an object")
                by_text = {str(question["question"]): question for question in ask.questions}
                values: dict[str, str] = {}
                for text, entry in given.items():
                    if text not in by_text:
                        return _invalid("Unknown question")
                    value = _answer_value(by_text[text], entry)
                    if isinstance(value, Response):
                        return value
                    values[text] = value
                done = registry.answer(ask.id, values, "dashboard")
        except KeyError:
            return _unknown()
        except SessionAskClosed:
            return api_error("Session ask is closed", 409, code="ask_closed", unchanged=NOTHING_MODIFIED)
        except SessionAskInvalid as exc:
            return _invalid(str(exc))
        return api_json_response({"state": done.state})

    return [
        loopback_route("/session-ask", create, methods=["POST"]),
        loopback_route("/session-ask/close", close, methods=["POST"]),
        loopback_route("/session-ask/channel", channel, methods=["POST"]),
        loopback_route("/session-ask/{ask_id}/wait", wait, methods=["POST"]),
        dashboard_route("/dashboard/api/session-questions", listing, methods=["GET"]),
        dashboard_route("/dashboard/api/session-questions/{ask_id}/answer", answer, methods=["POST"]),
    ]
