"""Installed clients discover native APIs and run signed Messages tools on a real gateway."""
from contextlib import closing
import http.client
import json
from pathlib import Path
import queue
import sys

from drivers import (Child, KEY, NEXT, READ, TEXT, Pi, check, check_client_version, environment,
                     private_json, shutdown_gateway)
from recovery import State, assert_history, native_events, server, stage


class Messages(State):
    output_limit = 2048

    def upstream(self, headers, body):
        phase = stage(body)
        check(headers.get("x-api-key") == "synthetic-client-primary", "messages_credential")
        check(body["model"] == "claude-haiku-5-5" and body["stream"] is True
              and body["max_tokens"] == self.output_limit and "thread" not in body, "stateless_messages")
        check(body["thinking"]["type"] == "adaptive" and body["output_config"]["effort"] == "low",
              "native_messages_effort")
        assert_history(body, phase, True, self.path, profile=False)
        self.attempts.append(phase)
        return 200, native_events(phase, self.path), "text/event-stream"


def main():
    case, directory, gateway_binary, binary, extension = sys.argv[1:]
    root = Path(directory)
    messages = Messages(True, root / "sample.txt")
    messages.path.write_text(TEXT + "\n", encoding="utf-8")
    with server(messages, False) as origin:
        run(case, root, gateway_binary, binary, extension, messages, origin)


def run(case, root, gateway_binary, binary, extension, messages, origin):
    env = environment(root)
    with Child([binary, "--version"], env, root) as process:
        version = process.wait(timeout=5).decode().strip()
    check_client_version(case, version)
    domains = ["deepseek", "google", "opencode-go", "openrouter", "modelbest",
               "aliyun-dashscope-cn", "aliyun-tokenplan-cn", "openai", "xiaomi"]
    providers = {
        domain: {"accounts": [{"name": "primary", "enabled": True,
                               "credential": {"alias": "primary"}}]}
        for domain in domains}
    providers["opencode-go"]["accounts"][0]["base_url"] = origin + "/v1"
    private_json(root / "accounts.json", {"version": 1, "providers": providers})
    private_json(root / "auth.json", {"version": 1, "agents": [
        {"agent_id": "fixture-agent", "key": KEY}]})
    bindings = {
        "deepseek-v4.1-flash-1017": ["deepseek-responses"],
        "claude-haiku-5-5": ["opencode-go-haiku-messages"],
        "minimax-m4": ["openrouter-minimax-m4-chat"],
        "glm-5.4": ["openrouter-glm-5.4-chat"],
        "step-5": ["openrouter-step-5-chat"],
        "mimo-v2.6-flash": ["opencode-go-mimo-flash-chat"],
        "mimo-v2.6-pro": ["opencode-go-mimo-pro-chat", "xiaomi-responses"],
        "gpt-6.2-sol": ["openai-sol-responses"],
        "gpt-6.3-astra": ["openai-astra-responses"],
        "gpt-6-luna": ["openai-luna-responses"],
        "minicpm5-15b-a2.5b": ["modelbest-minicpm5-15b-a2.5b-chat"],
        "MiniCPM-V-4.7-1B": ["modelbest-minicpm-v-4.7-1b-chat"],
        "MiniCPM-V-4.7-35B-A3B": ["modelbest-minicpm-v-4.7-35b-a3b-chat"],
        "gemini-4-hydrogen": ["google-gemini-4-hydrogen-interactions"],
        "qwen4-max": ["tokenplan-qwen4-responses"],
        "kimi-k3.1-pro": ["dashscope-kimi-chat"],
        "qwen3.8-flash": ["dashscope-flash-responses", "aliyun-tokenplan-cn-responses"],
    }
    models = {
        model: {"candidates": [{"binding": binding} for binding in selected]}
        for model, selected in bindings.items()}
    # The test origin replaces Go's context evidence. Declare its side of the mixed route.
    models["mimo-v2.6-pro"]["candidates"][0]["context_window_tokens"] = 1048576
    private_json(root / "models.json", {"version": 1, "models": models})
    private_json(root / "gateway.json", {"version": 1, "bind": "127.0.0.1:0",
        "accounts_file": "accounts.json", "auth_file": "auth.json", "models_file": "models.json",
        "credentials_dir": str(root / "credentials"), "oauth": {"renewal_timeout_ms": 0}})
    gateway = Child([gateway_binary, "--config", str(root / "gateway.json")], env, root)
    failed = False
    try:
        try:
            ready = gateway.first_line.get(timeout=10).decode()
        except queue.Empty:
            raise RuntimeError("discovery_gateway_readiness") from None
        prefix = "MorphieCore listening on http://127.0.0.1:"
        check(ready.startswith(prefix), "discovery_gateway_loopback")
        port = int(ready.removeprefix(prefix))
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as connection:
            connection.request("GET", "/v1/morphiecore/models", headers={"authorization": "Bearer " + KEY})
            response = connection.getresponse()
            data = response.read((1 << 20) + 1)
            check(response.status == 200 and len(data) <= 1 << 20, "discovery_document")
            document = json.loads(data)
        directory = {row["id"]: row for row in document["data"]}
        if case == "opencode-discovery":
            from opencode_discovery import exercise, restore
            native = next(item["generation"] for item in directory["claude-haiku-5-5"]["interfaces"]
                          if item["protocol"] == "messages")
            messages.output_limit = native["token_limits"]["max_output_tokens"] or 2048
            exercise(binary, env, root, extension, port, messages.path, set(bindings))
            check(not messages.errors and messages.attempts == [1, 2, 3], "opencode_messages_tool_replay")
            shutdown_gateway(gateway)
            gateway = None
            restore(binary, env, root, set(bindings))
            print(json.dumps({"case": case, "version": version, "models": len(directory), "offline": True,
                              "messages_attempts": len(messages.attempts)}), flush=True)
            return
        agent = root / "pi-agent"
        agent.mkdir(mode=0o700)
        env.update(MORPHIECORE_API_KEY=KEY, PI_CODING_AGENT_DIR=str(agent), PI_OFFLINE="1")
        check(directory["mimo-v2.6-pro"]["upstream_protocols"] == ["chat_completions", "responses"],
              "mixed_binding_protocols")
        check(directory["gemini-4-hydrogen"]["upstream_protocols"] == ["interactions"],
              "google_native_protocol")
        check(directory["claude-haiku-5-5"]["upstream_protocols"] == ["messages"],
              "anthropic_native_protocol")
        apis = {"responses": "openai-responses", "chat_completions": "openai-completions",
                "messages": "anthropic-messages"}
        selected = {model: row["preferred_interface"]["protocol"]
                    if row["preferred_interface"]["protocol"] in apis else "responses"
                    for model, row in directory.items()}
        check(selected["minimax-m4"] == "chat_completions", "native_chat_preflight")
        check(selected["claude-haiku-5-5"] == "messages", "native_messages_preflight")
        rows = {model: next(iface["generation"] for iface in row["interfaces"]
                if iface["protocol"] == selected[model])
                for model, row in directory.items()}
        check(set(rows) == set(bindings), "public_model_identity")
        deepseek = rows["deepseek-v4.1-flash-1017"]["token_limits"]
        check(deepseek["context_window_tokens"] == 1048576, "native_service_capacity_missing")
        check(rows["gemini-4-hydrogen"]["token_limits"]["context_window_tokens"] == 1048576
              and rows["gemini-4-hydrogen"]["token_limits"]["max_input_tokens"] is None,
              "unified_context_window_is_not_input_capacity")
        check(rows["mimo-v2.6-pro"]["token_limits"]["context_window_tokens"] == 1048576
              and rows["mimo-v2.6-pro"]["token_limits"]["max_output_tokens"] == 131072,
              "mixed_mimo_common_window_and_output_limit")
        check(any(domain["placement"] == "tool_result" and domain["source"] == "inline"
                  and domain["detail"] == "auto" and "image/png" in domain.get("mime_types", ())
                  for domain in rows["qwen3.8-flash"]["input"]["image"]),
              "qwen_flash_discovered_tool_image_domain")
        for model in bindings:
            if "minicpm" in model.lower():
                reasoning = rows[model]["reasoning"]
                check("disabled" in reasoning["activation"]["values"],
                      "minicpm_thinking_off")
                check("medium" in reasoning["effort"]["reasoning"]["values"],
                      "minicpm_standard_effort_carrier")
        policy = {"baseUrl": f"http://127.0.0.1:{port}", "protocols": list(apis),
                  "contextWindow": 131072, "maxTokens": 2048, "timeoutSeconds": 5,
                  "modelOverrides": {"MiniCPM-V-4.7-1B": {"contextWindow": 200000},
                                     "glm-5.4": {"maxTokens": 48000},
                                     "claude-haiku-5-5": {"maxTokens": 2048}}}
        expected = {}
        for model, generation in rows.items():
            limits = generation["token_limits"]
            window = limits["context_window_tokens"] or limits["max_input_tokens"] or policy["contextWindow"]
            override = policy["modelOverrides"].get(model, {})
            window = min(window, override.get("contextWindow", window))
            output = limits["max_output_tokens"] or override.get("maxTokens", policy["maxTokens"])
            image = any(
                domain["placement"] == "user" and domain["source"] == "inline"
                and domain["detail"] == ("auto" if selected[model] == "responses" else "omitted")
                and domain["state"] in ("faithful", "approved_adaptation")
                and domain.get("mime_types")
                for domain in generation["input"]["image"]
            )
            expected[model] = {"contextWindow": window,
                               "maxTokens": min(output, override.get("maxTokens", output), window),
                               "input": ["text", "image"] if image else ["text"]}
        check(expected["gpt-6.2-sol"] == {"contextWindow": 1050000, "maxTokens": 128000,
                                         "input": ["text", "image"]}, "sol_discovered_vision_and_capacity")
        check(expected["gpt-6.3-astra"] == {"contextWindow": 1050000, "maxTokens": 128000,
                                           "input": ["text", "image"]}, "astra_discovered_vision_and_capacity")
        check(expected["qwen3.8-flash"] == {"contextWindow": 1000000, "maxTokens": 131072,
                                          "input": ["text", "image"]}, "qwen_flash_discovered_vision_and_capacity")
        check(expected["qwen4-max"] == {"contextWindow": 1000000, "maxTokens": 262144,
                                       "input": ["text", "image"]}, "qwen4_output_not_capped_by_context_fallback")
        check(expected["minimax-m4"] == {"contextWindow": 1000000, "maxTokens": 524288,
                                         "input": ["text", "image"]}, "openrouter_m4_vision_and_capacity")
        check(rows["glm-5.4"]["token_limits"]["max_output_tokens"] == 131072
              and expected["glm-5.4"] == {"contextWindow": 1048576, "maxTokens": 48000,
                                          "input": ["text", "image"]}, "openrouter_glm_endpoint_limit_and_override")
        check(expected["minicpm5-15b-a2.5b"] == {"contextWindow": 512000, "maxTokens": 2048,
                                               "input": ["text"]}, "minicpm5_endpoint_output_unknown")
        for model in expected:
            expected[model]["api"] = apis[selected[model]]
        private_json(root / "expected.json", expected)
        private_json(root / "policy.json", {"morphiecore": policy})
        env["PI_EXTENSIONS_CONFIG"] = str(root / "policy.json")
        private_json(agent / "models.json", {"providers": {"morphiecore": {"apiKey": "$MORPHIECORE_API_KEY"}}})
        private_json(agent / "settings.json", {"cacheWarming": "off", "retry": {"enabled": False},
                                                "compaction": {"enabled": False}})
        package = Path(binary).resolve().parents[1] / "lib/pi/node_modules/@earendil-works/pi-coding-agent"
        with Child(["node", str(Path(__file__).with_suffix(".mjs")), str(package), extension, str(root)], env, root) as process:
            seeded = json.loads(process.wait(timeout=40))
        check(len(seeded["discovered"]) == len(expected), "native_refresh_count")
        with Pi(binary, env, root, "claude-haiku-5-5", provider="morphiecore",
                extensions=[extension]) as client:
            client.prompt(f"{READ}: Read {messages.path}, then answer.", ["toolUse", "stop"])
            client.prompt(f"{NEXT}: Repeat the answer without reading again.", ["stop"])
        check(not messages.errors and messages.attempts == [1, 2, 3], "messages_tool_replay")
    except Exception:
        failed = True
        raise
    finally:
        if gateway is not None:
            shutdown_gateway(gateway, failed=failed)
    # The real RPC client must restore the native store without contacting a gateway.
    with Pi(binary, env, root, "deepseek-v4.1-flash-1017", provider="morphiecore",
            extensions=[extension]) as client:
        available, _ = client.command("get_available_models")
        actual = {model["id"]: {key: model[key] for key in ["api", "contextWindow", "maxTokens", "input"]}
                  for model in available["models"]
                  if model["provider"] == "morphiecore"}
        check(actual == expected, "offline_native_store_restore")
        for model, limits in expected.items():
            client.command("set_model", provider="morphiecore", modelId=model)
            state, _ = client.command("get_state")
            stats, _ = client.command("get_session_stats")
            check(all(state["model"][key] == value for key, value in limits.items()),
                  "selected_rpc_planning_limits")
            check(stats["contextUsage"]["contextWindow"] == limits["contextWindow"], "rpc_context_accounting")
    print(json.dumps({"case": case, "version": version, "status": "passed",
                      "messages_attempts": len(messages.attempts), "models": actual}), flush=True)


if __name__ == "__main__":
    main()
