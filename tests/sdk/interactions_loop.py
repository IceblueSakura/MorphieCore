"""Pinned Google GenAI SDK (`google-genai==2.33.0`) Interactions over loopback gateway."""
import json
import sys
from urllib.parse import urlsplit

import google.genai as genai
from google.genai import errors as genai_errors
from sdk_support import check, require_sdk

require_sdk("google-genai")
origin = sys.argv[1]
model = sys.argv[2]
structured_model = sys.argv[3]
assert urlsplit(origin).hostname == "127.0.0.1"

client = genai.Client(
    api_key="synthetic-gateway-client-token-0001",
    http_options={"base_url": origin},
)

# 1. Non-streaming plain text generation (`x-goog-api-key` sent automatically by SDK).
plain = client.interactions.create(
    model=model,
    input="plain",
    system_instruction="Be brief.",
    store=False,
)
check(plain.id.startswith("int_"), f"unexpected id: {plain.id}")
check(plain.status == "completed", f"unexpected status: {plain.status}")
check(plain.output_text == "done", f"unexpected output_text: {plain.output_text!r} steps={plain.steps!r}")
check(plain.usage.total_output_tokens == 5, f"unexpected usage: {plain.usage}")

# 2. Streaming SSE text generation (`interaction.created` -> `step.*` -> `interaction.completed`).
events = []
deltas = []
with client.interactions.create(
    model=model,
    input="plain",
    stream=True,
    store=False,
) as stream:
    for ev in stream:
        events.append(ev.event_type)
        if ev.event_type == "step.delta" and getattr(ev.delta, "type", None) == "text":
            deltas.append(ev.delta.text)
check("interaction.created" in events, f"missing interaction.created: {events}")
check("interaction.completed" in events, f"missing interaction.completed: {events}")
check("".join(deltas) == "done", f"unexpected stream text: {deltas}")

# 3. Multi-turn function calling + thought summary + sealed `mc1.` signature replay.
tools = [
    {
        "type": "function",
        "name": "read",
        "description": "Read a synthetic item",
        "parameters": {"type": "object", "properties": {}},
    }
]
turn1 = client.interactions.create(
    model=model,
    input="Read.",
    tools=tools,
    store=False,
)
check(turn1.status == "requires_action", f"unexpected turn1 status: {turn1.status}")
thought = next(o for o in turn1.steps if o.type == "thought")
call = next(o for o in turn1.steps if o.type == "function_call")
check(thought.signature and thought.signature.startswith("mc1."), f"bad sig: {thought.signature}")
check("synthetic-thought" not in thought.signature, "raw upstream signature leaked")
check(call.name == "read" and call.id == "c1", f"unexpected call: {call}")

turn2 = client.interactions.create(
    model=model,
    tools=tools,
    store=False,
    input=[
        {"type": "user_input", "content": [{"type": "text", "text": "Read."}]},
        *[o.model_dump(exclude_none=True) for o in turn1.steps],
        {
            "type": "function_result",
            "call_id": call.id,
            "name": call.name,
            "result": "ok",
        },
    ],
)
check(turn2.status == "completed" and turn2.output_text == "done", f"turn2 failed: {turn2}")

# 4. Structured JSON output (`response_format`).
structured = client.interactions.create(
    model=structured_model,
    input="structured",
    response_format={
        "type": "text",
        "mime_type": "application/json",
        "schema": {
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"],
        },
    },
    store=False,
)
check(
    structured.status == "completed" and json.loads(structured.output_text) == {"answer": "ok"},
    f"unexpected structured result: {structured}",
)

# 5. Stateful freeze enforcement via SDK exceptions (400 stateful_api_disabled).
for action in (
    lambda: client.interactions.create(model=model, input="plain", store=True),
    lambda: client.interactions.create(
        model=model, input="plain", previous_interaction_id="int_prev"
    ),
    lambda: client.interactions.get("int_1"),
    lambda: client.interactions.delete("int_1"),
    lambda: client.interactions.cancel("int_1"),
):
    raised = False
    try:
        action()
    except Exception as exc:
        raised = True
        raw = str(exc)
        check("stateful_api_disabled" in raw, f"expected stateful_api_disabled, got: {raw}")
    check(raised, "expected stateful call to raise")

print(json.dumps({"ok": True, "stream_events": len(events), "sig_prefix": thought.signature[:4]}))
