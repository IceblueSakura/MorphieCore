"""Exercise the Desktop server plugin via OpenCode's own integration and model APIs."""
from contextlib import closing
import base64
import http.client
import json
from pathlib import Path
import shutil
import signal
import time
from urllib.parse import urlsplit

from drivers import Child, KEY, NEXT, READ, TEXT, check, opencode_prompt, private_json


def exercise(binary, env, root, extension, port, path, expected):
    config = Path(env["XDG_CONFIG_HOME"]) / "opencode"
    plugins = config / "plugins"
    plugins.mkdir(parents=True)
    shutil.copyfile(extension, plugins / "morphiecore.js")
    private_json(config / "opencode.json", {"update": "disable", "share": "disabled", "snapshots": False,
        "warming": False, "permissions": [{"action": "*", "resource": "*", "effect": "deny"},
                                          {"action": "read", "resource": "*", "effect": "allow"}]})
    env.update(OPENCODE_PASSWORD="synthetic-discovery", OPENCODE_DISABLE_AUTOUPDATE="1",
               OPENCODE_DISABLE_MODELS_FETCH="1", OPENCODE_DISABLE_PROJECT_CONFIG="1")
    with Child([binary, "serve", "--hostname", "127.0.0.1", "--port", "0"], env, root) as server:
        ready = server.first_line.get(timeout=10).decode()
        check(ready.startswith("server listening on http://127.0.0.1:"), "opencode_startup")
        origin = ready.removeprefix("server listening on ")

        def api(route, payload=None):
            headers = {"authorization": "Basic " + base64.b64encode(b"opencode:synthetic-discovery").decode(),
                       "content-type": "application/json"}
            with closing(http.client.HTTPConnection("127.0.0.1", urlsplit(origin).port, timeout=8)) as conn:
                conn.request("POST" if payload else "GET", "/api/" + route,
                             json.dumps(payload) if payload else None, headers)
                reply = conn.getresponse()
                check(reply.status == (204 if payload else 200), f"opencode_{route}_{reply.status}")
                if not payload:
                    return json.loads(reply.read(4 << 20))["data"]

        def models():
            return {m["id"]: m for m in api("model") if m["providerID"] == "morphiecore"}

        # A newly opened location can answer before its server plugins have registered.
        deadline = time.monotonic() + 8
        while not any(item["id"] == "morphiecore" for item in api("integration")):
            check(time.monotonic() < deadline, "opencode_plugin_deadline")
            time.sleep(0.05)
        check(not models(), "opencode_unconnected_models")
        method, = api("integration/morphiecore")["methods"]
        check(method["type"] == "key" and method["form"][0]["key"] == "origin", "opencode_connection_form")
        api("integration/morphiecore/connect/key", {"key": KEY, "answer": {"origin": f"http://127.0.0.1:{port}"}})
        deadline = time.monotonic() + 8
        while not (rows := models()):
            check(time.monotonic() < deadline, "opencode_catalog_deadline")
            time.sleep(0.05)
        check(set(rows) == expected, "opencode_catalog_identity")
        check(KEY not in json.dumps([api("provider/morphiecore"), rows]), "opencode_key_disclosure")
        check(rows["minimax-m4"]["package"] == "@opencode/ai/providers/openai-compatible", "opencode_chat")
        vision = rows["gpt-6.3-astra"]
        check(vision["package"] == "@opencode/ai/providers/openai-compatible-responses"
              and vision["limit"]["context"] == 1050000 and vision["limit"]["output"] == 128000
              and "image" in vision["capabilities"]["input"], "opencode_vision")
        model = "morphiecore/claude-haiku-5-5#low"
        session, events = opencode_prompt(binary, env, root, f"{READ}: Read {path}, then answer.",
                                          "discovery", origin=origin, model=model)
        read, = [event["part"] for event in events if event["type"] == "tool_use"]
        check(read["tool"] == "read" and TEXT in read["state"]["output"], "opencode_discovery_read")
        opencode_prompt(binary, env, root, f"{NEXT}: Repeat the answer without reading again.",
                        "discovery", session, origin, model=model)
        server.process.send_signal(signal.SIGINT)


def restore(binary, env, root, expected):
    with Child([binary, "models", "--standalone"], env, root) as client:
        lines = client.wait(timeout=12).decode().splitlines()
    check({line.removeprefix("morphiecore/") for line in lines if line.startswith("morphiecore/")} == expected,
          "opencode_offline_model_restore")
