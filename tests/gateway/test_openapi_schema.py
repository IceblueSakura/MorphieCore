"""Independent public OpenAPI structure and operation-specific value expectations."""
import copy
from decimal import Decimal
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, FormatChecker

def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON object key: {key}")
        result[key] = value
    return result


DOCUMENT = json.loads(
    (Path(__file__).resolve().parents[2] / "docs/openapi.json").read_text(),
    object_pairs_hook=unique_object,
)
SCHEMAS = DOCUMENT["components"]["schemas"]


def reference_tokens(pointer):
    if not pointer.startswith("#/"):
        raise ValueError(f"expected a local reference: {pointer}")
    return tuple(part.replace("~1", "/").replace("~0", "~")
                 for part in pointer[2:].split("/"))


def references(value):
    if isinstance(value, dict):
        if "$ref" in value:
            yield reference_tokens(value["$ref"])
        for child in value.values():
            yield from references(child)
    elif isinstance(value, list):
        for child in value:
            yield from references(child)


def resolve_reference(tokens):
    target = DOCUMENT
    for part in tokens:
        target = target[int(part)] if isinstance(target, list) else target[part]
    return target


def validator(name):
    return Draft202012Validator({
        "$ref": f"#/components/schemas/{name}",
        "components": {"schemas": SCHEMAS},
    }, format_checker=FormatChecker())


class OpenApiSchemaTests(unittest.TestCase):
    def test_video_request_admits_each_model_at_its_own_duration_floor(self):
        check = validator("VideoRequest")
        for model, minimum in (
            ("grok-imagine-video-1.5-lite", 1),
            ("wan3.0-video", 2),
            ("happyhorse-1.1-t2v", 3),
        ):
            with self.subTest(model=model):
                request = {"model": model, "prompt": "paper boat", "duration": minimum}
                check.validate(request)
                self.assertFalse(check.is_valid({**request, "duration": minimum - 1}))
                self.assertFalse(check.is_valid({**request, "resolution": "1080p"}))
                self.assertFalse(check.is_valid({**request, "callback_url": "https://example.invalid"}))

    def test_projected_system_one_profiles_admit_only_plain_text_noul(self):
        request_schema = validator("SystemOneDecisionRequest")
        result_schema = validator("SystemOneDecisionResult")
        question = {"type": "noul", "instructions": "Did it arrive?"}
        for model, limit in (("gemini-decision-1", 1000), ("gpt-6-luna-noul", 400)):
            with self.subTest(model=model):
                request = {"model": model, "state": "The parcel arrived.", "questions": {"arrival": question}}
                request_schema.validate(request)
                self.assertFalse(request_schema.is_valid({**request, "state": {"arrived": True}}))
                self.assertFalse(request_schema.is_valid({**request, "questions": {
                    **request["questions"], "priority": {"type": "score", "criteria": ["normal", "urgent"]},
                }}))
                self.assertFalse(request_schema.is_valid({
                    **request, "questions": {str(i): question for i in range(limit + 1)},
                }))
                result = {"model": model, "answers": {"arrival": {"type": "noul", "noul": 0.08}},
                          "usage": {"input_tokens": 71, "output_tokens": 0}}
                result_schema.validate(result)
                self.assertFalse(result_schema.is_valid({**result, "answers": {
                    "arrival": {**result["answers"]["arrival"], "confidence": 0.92},
                }}))

    def test_decision_profiles_keep_native_discovery_and_request_shapes_separate(self):
        openai = {"model": "gpt-6-luna",
                  "input": [{"role": "user", "content": [{"type": "input_json", "data": {"role": "system"}}]}],
                  "questions": [{"type": "choice", "instructions": "choose",
                                 "choices": [{"value": True}, {"value": "true"}]}]}
        typesafe = {"model": "jev-1.14.0", "state": [{"role": "system"}],
                    "questions": {"priority": {"type": "score", "criteria": ["low", "high"]}}}
        for native, wrong, schema in (
            (openai, typesafe, "OpenAiDecisionRequest"),
            (typesafe, openai, "SystemOneDecisionRequest"),
        ):
            check = validator(schema)
            check.validate(native)
            self.assertFalse(check.is_valid(wrong))
        meta = {"name": "jev-1.14.0", "description": "Typed decisions", "release_date": "2026-10-14"}
        check = validator("SystemOneModelList")
        check.validate({"models": [meta]})
        self.assertFalse(check.is_valid({"models": [{**meta, "release_date": "2026-10-14T20:14:00Z"}]}))
        self.assertFalse(check.is_valid({"object": "list", "data": []}))

    def test_messages_versions_and_legacy_sampling_match_intake(self):
        parameters = DOCUMENT["paths"]["/v1/messages"]["post"]["parameters"]
        version = next(p for p in parameters if p.get("name") == "anthropic-version")
        self.assertEqual(version["in"], "header")
        self.assertTrue(version["required"])
        check = Draft202012Validator(version["schema"])
        check.validate("2026-10-21")
        check.validate("2023-06-01")
        for value in ("", "2026-10-22", "2026-10-21,2026-10-21", None):
            self.assertFalse(check.is_valid(value))
        body = {"model": "synthetic", "max_tokens": 32,
                "messages": [{"role": "user", "content": "go"}]}
        request = validator("MessagesRequest")
        request.validate(body)
        request.validate({**body, "unknown_extension": True})
        for field in ("temperature", "top_p", "top_k"):
            for value in (None, 0, 1):
                request.validate({**body, field: value})
            for value in (-1, True, "invalid"):
                self.assertFalse(request.is_valid({**body, field: value}))
        for value in (1.0, 1e0, 10e-1):
            request.validate({**body, "top_k": value})
        for field in ("temperature", "top_p"):
            request.validate({**body, field: Decimal("1e-1000")})
            for value in (Decimal("1.0000000000000001"), Decimal("-1e-1000")):
                self.assertFalse(request.is_valid({**body, field: value}))
        for field, value in (("temperature", 1.1), ("top_p", 2), ("top_k", 0.5),
                             ("top_k", 18446744073709551616)):
            self.assertFalse(request.is_valid({**body, field: value}))

    def test_request_format_and_known_messages_controls_are_nonnull(self):
        chat = {"model": "synthetic", "messages": []}
        responses = {"model": "synthetic", "input": "go"}
        messages = {"model": "synthetic", "max_tokens": 32, "messages": []}
        for schema, body, valid, invalid in (
            ("ChatRequest", chat, {"response_format": {"type": "text"}}, {"response_format": None}),
            ("ResponsesRequest", responses, {"text": {"format": {"type": "text"}}}, {"text": {"format": None}}),
            ("MessagesRequest", messages, {"output_config": {"effort": "low"}}, {"output_config": {"effort": None}}),
            ("MessagesRequest", messages, {"output_config": {"format": {"type": "json_schema"}}}, {"output_config": {"format": None}}),
            ("MessagesRequest", messages, {"tool_choice": {"type": "auto", "disable_parallel_tool_use": False}},
                {"tool_choice": {"type": "auto", "disable_parallel_tool_use": None}}),
        ):
            validator(schema).validate(body)
            validator(schema).validate({**body, **valid})
            self.assertFalse(validator(schema).is_valid({**body, **invalid}))
        self.assertFalse(validator("ResponsesRequest").is_valid({**responses, "text": None}))
        request = validator("MessagesRequest")
        request.validate({**messages, "messages": [
            {"role": "user", "content": "go"},
            {"role": "system", "output_config": {"effort": "medium"}},
        ]})
        for message in (
            {"role": "user", "content": "go", "output_config": {"effort": "high"}},
            {"role": "assistant", "content": "answer", "output_config": {}},
            {"role": "system", "content": [], "output_config": {"effort": None}},
            {"role": "system", "content": [], "output_config": None},
            {"role": "system", "content": "go", "output_config": {"format": {}}},
        ):
            self.assertFalse(request.is_valid({**messages, "messages": [message]}))

    def test_standard_requests_ignore_provider_bags_but_validate_known_effort(self):
        for name, body in (
            ("ChatRequest", {"model": "synthetic", "messages": []}),
            ("ResponsesRequest", {"model": "synthetic", "input": "go"}),
        ):
            for field in ("enable_thinking", "thinking_budget", "top_k", "preserve_thinking",
                          "extra_body", "parameters", "session_id"):
                for value in (None, False, 32, {"private": "ignored"}):
                    validator(name).validate({**body, field: value})
        chat = {"model": "synthetic", "messages": []}
        validator("ChatRequest").validate({**chat, "reasoning_effort": "low"})
        self.assertFalse(validator("ChatRequest").is_valid({**chat, "reasoning_effort": "invalid"}))

    def test_native_identity_and_history_reading_use_distinct_bounded_carriers(self):
        messages = {"model": "synthetic", "max_tokens": 64,
                    "messages": [{"role": "user", "content": "go"}]}
        for value in (None, "", "用" * 512):
            validator("MessagesRequest").validate({**messages, "metadata": {"user_id": value}})
        for value in ({"metadata": None}, {"metadata": {"user_id": 1}},
                      {"metadata": {"user_id": "x" * 513}}):
            self.assertFalse(validator("MessagesRequest").is_valid({**messages, **value}))

    def test_generation_routes_by_neutral_headers_and_ignores_body_session_extensions(self):
        parameter = DOCUMENT["components"]["parameters"]["ConversationId"]
        self.assertEqual(parameter["in"], "header")
        self.assertEqual(parameter["name"], "X-MorphieCore-Conversation-Id")
        self.assertFalse(parameter["required"])
        check = Draft202012Validator(parameter["schema"])
        for value in ("synthetic-conversation", "x" * 256):
            check.validate(value)
        for value in ("", " ", "x,y", "x\ny", "中文", "x" * 257):
            self.assertFalse(check.is_valid(value))
        for path, schema, body in (
            ("/v1/chat/completions", "ChatRequest", {"model": "synthetic", "messages": []}),
            ("/v1/responses", "ResponsesRequest", {"model": "synthetic", "input": "hello"}),
            ("/v1/messages", "MessagesRequest", {
                "model": "synthetic", "max_tokens": 64,
                "messages": [{"role": "user", "content": "hello"}],
            }),
            ("/v1beta/interactions", "InteractionsRequest", {
                "model": "synthetic", "input": "hello",
            }),
        ):
            validator(schema).validate(body)
            self.assertIn({"$ref": "#/components/parameters/ConversationId"},
                          DOCUMENT["paths"][path]["post"]["parameters"])
            for value in (None, "upstream-session"):
                validator(schema).validate({**body, "session_id": value})
        messages = DOCUMENT["paths"]["/v1/messages"]["post"]["responses"]
        self.assertIn("402", messages)
        self.assertIn("529", messages)
        for status in ("401", "405"):
            self.assertEqual(messages[status]["$ref"], "#/components/responses/MessagesError")
        self.assertFalse(validator("MessagesRequest").is_valid({
            "model": "synthetic", "messages": [{"role": "user", "content": "hello"}],
        }))
        chat = {"model": "synthetic", "messages": [], "max_tokens": 8}
        validator("ChatRequest").validate(chat)
        self.assertFalse(validator("ChatRequest").is_valid({**chat, "max_completion_tokens": 8}))
        custom = {"model": "synthetic", "messages": [],
                  "tools": [{"type": "custom", "custom": {"name": "sql", "format": {
                      "type": "grammar", "grammar": {"syntax": "regex", "definition": "SELECT [0-9]+"}}}}],
                  "tool_choice": {"type": "custom", "custom": {"name": "sql"}}}
        validator("ChatRequest").validate(custom)
        malformed = copy.deepcopy(custom)
        malformed["tools"][0]["custom"]["format"]["grammar"]["syntax"] = "unknown"
        self.assertFalse(validator("ChatRequest").is_valid(malformed))

    def test_all_component_schemas_and_local_references_are_valid(self):
        for schema in SCHEMAS.values():
            Draft202012Validator.check_schema(schema)
        for tokens in references(DOCUMENT):
            self.assertIsInstance(resolve_reference(tokens), dict)

    def test_component_schemas_are_reachable_from_public_paths(self):
        pending = list(references(DOCUMENT["paths"]))
        visited = set()
        while pending:
            tokens = pending.pop()
            if tokens not in visited:
                visited.add(tokens)
                pending.extend(references(resolve_reference(tokens)))
        reachable = {tokens[2] for tokens in visited
                     if tokens[:2] == ("components", "schemas") and len(tokens) >= 3}
        self.assertEqual(set(SCHEMAS) - reachable, set(), "unreachable public schemas")


class EmbeddingSchemaTests(unittest.TestCase):
    def test_text_encoding_request_and_scoped_token_input_shapes(self):
        check = validator("EmbeddingRequest")
        request = {"model": "synthetic-vector", "input": "hello"}
        check.validate(request)
        check.validate({**request, "input": ["first", "第二条"], "dimensions": 2,
                        "encoding_format": "float", "user": "synthetic"})
        check.validate({**request, "encoding_format": "base64"})
        check.validate({**request, "input": [1, 2]})
        check.validate({**request, "input": [[1, 2], [3]]})
        for controls in (
            {"input": ""}, {"input": []}, {"input": ["x", ""]},
            {"input": [-1]}, {"input": [True]}, {"input": [[]]},
            {"input": [4294967296]}, {"input": ["x", 1]}, {"input": None},
            {"input": ["x"] * 129}, {"dimensions": 0}, {"dimensions": True},
            {"dimensions": None}, {"dimensions": 8193},
            {"encoding_format": "binary"}, {"encoding_format": None},
            {"stream": False}, {"provider": None}, {"_openbridge": {}}, {"user": None},
        ):
            self.assertFalse(check.is_valid({**request, **controls}))
        post = DOCUMENT["paths"]["/v1/embeddings"]["post"]
        self.assertEqual(post["requestBody"]["content"]["application/json"]["schema"]["$ref"],
                         "#/components/schemas/EmbeddingRequest")

    def test_complete_embedding_response_requires_usage_counters(self):
        check = validator("EmbeddingResponse")
        response = {"object": "list", "model": "reported-vector",
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.5, -0.125]}],
                    "usage": {"prompt_tokens": 2, "total_tokens": 2}}
        check.validate(response)
        check.validate({**response, "data": [{"object": "embedding", "index": 0,
                                            "embedding": "AAAAPwAAAL4="}]})
        check.validate({**response, "usage": {"prompt_tokens": 0, "total_tokens": 0}})
        for pointer in ("object", "model", "data", "usage"):
            changed = copy.deepcopy(response)
            del changed[pointer]
            self.assertFalse(check.is_valid(changed))
        for data in ([], [{"object": "embedding", "index": -1, "embedding": [1]}],
                     [{"object": "embedding", "index": 0, "embedding": []}],
                     [{"object": "embedding", "index": 0, "embedding": "not-base64"}]):
            self.assertFalse(check.is_valid({**response, "data": data}))
        for usage in (None, 0, {}, {"prompt_tokens": 1}, {"total_tokens": 1},
                      {"prompt_tokens": True, "total_tokens": 1},
                      {"prompt_tokens": -1, "total_tokens": 0}):
            self.assertFalse(check.is_valid({**response, "usage": usage}))


class ImageSchemaTests(unittest.TestCase):
    def test_request_counts_presence_and_control_constraints(self):
        check = validator("ImageGenerationRequest")
        request = {"model": "public-image", "prompt": "synthetic"}
        check.validate(request)
        for n in (None, 1, 2, 10):
            check.validate({**request, "n": n})
        for n in (0, -1, 11, 1.5, True, "2", [], {}):
            self.assertFalse(check.is_valid({**request, "n": n}))
        for controls in (
            {"provider": {}}, {"_openbridge": {}},
            {"output_compression": 1}, {"output_format": "png", "output_compression": 0},
            {"output_format": "jpeg", "background": "transparent"},
            {"size": "0x1"}, {"size": "65537x1"}, {"user": None},
            {"stream": True, "n": 2}, {"partial_images": 1}, {"partial_images": 4},
        ):
            self.assertFalse(check.is_valid({**request, **controls}))
        check.validate({**request, "stream": True, "partial_images": 3, "n": 1})
        check.validate({**request, "n": 2, "output_format": "webp",
                        "background": "transparent", "output_compression": 80,
                        "safety_identifier": "sid-1"})

    def test_edit_request_and_multipart_route(self):
        check = validator("ImageEditRequest")
        check.validate({"model": "public-image", "prompt": "edit", "image": "png-bytes"})
        check.validate({
            "model": "public-image", "prompt": "edit",
            "image[]": ["a", "b"], "mask": "m",
            "input_fidelity": "high", "safety_identifier": "sid-1",
            "output_format": "webp", "output_compression": 80,
            "stream": True, "partial_images": 2, "n": 1,
        })
        for invalid in (
            {"model": "public-image", "prompt": "edit"},
            {"model": "public-image", "prompt": "edit", "image": "a", "image[]": ["b"]},
            {"model": "public-image", "prompt": "edit", "image": "a", "moderation": "low"},
            {"model": "public-image", "prompt": "edit", "image": "a", "stream": True, "n": 2},
            {"model": "public-image", "prompt": "edit", "image": "a", "partial_images": 1},
        ):
            self.assertFalse(check.is_valid(invalid))
        for path in ("/v1/images/generations", "/v1/images/edits"):
            self.assertIn("text/event-stream", DOCUMENT["paths"][path]["post"]["responses"]["200"]["content"])
        post = DOCUMENT["paths"]["/v1/images/edits"]["post"]
        self.assertEqual(set(post["requestBody"]["content"]), {"multipart/form-data", "application/json"})
        self.assertEqual(post["requestBody"]["content"]["multipart/form-data"]["schema"],
                         {"$ref": "#/components/schemas/ImageEditRequest"})

    def test_vision_file_reference_requires_the_gateway_id_and_native_edit_profile(self):
        check = validator("ImageFileEditRequest")
        public = "file-mc_0123456789abcdef0123456789abcdef"
        request = {"model": "gpt-image-2.6-flare", "prompt": "edit", "images": [{"file_id": public}]}
        check.validate(request)
        for changes in (
            {"images": [{"file_id": "file-native"}]},
            {"images": [{"image_url": "https://example.invalid"}]},
            {"images": [{"file_id": public}] * 2},
            {"model": "gpt-image-2.6-sunburst"},
            {"stream": True},
        ):
            self.assertFalse(check.is_valid({**request, **changes}))
        upload = validator("VisionFileCreate")
        upload.validate({"purpose": "vision", "file": "png",
                         "expires_after[anchor]": "created_at", "expires_after[seconds]": 3600})
        self.assertFalse(upload.is_valid({"purpose": "vision", "file": "png", "expires_after[seconds]": 3600}))
        self.assertFalse(upload.is_valid({"purpose": "user_data", "file": "png"}))

    def test_response_collection_shape_and_shared_reports(self):
        check = validator("ImageGenerationResponse")
        response = {"created": 7, "data": [{"b64_json": "AQID"}, {"b64_json": "BAUG"}],
                    "output_format": "png", "size": "2x3", "background": "opaque",
                    "quality": "high"}
        check.validate(response)
        for n in (1, 10):
            check.validate({**response, "data": [{"b64_json": "AQID"}] * n})
        for data in ([], None, [{"b64_json": "AQID"}] * 11,
                     [{"url": "https://example.invalid"}],
                     [{"b64_json": "AQID"}, {"b64_json": ""}],
                     [{"b64_json": "AQID", "media_type": "image/png"}]):
            self.assertFalse(check.is_valid({**response, "data": data}))
        changed = copy.deepcopy(response)
        changed.update(output_format="jpeg", background="transparent")
        self.assertFalse(check.is_valid(changed))
        for field in ("output_format", "size", "background", "quality", "usage"):
            check.validate({**response, field: None})
        # Base64 syntax, decoded budgets, count satisfaction and EOF are runtime
        # constraints; contentEncoding alone is not a binary validator.

    def test_standard_images_routes_omit_custom_profile_header(self):
        for path in ("/v1/images/generations", "/v1/images/edits"):
            post = DOCUMENT["paths"][path]["post"]
            self.assertNotIn("parameters", post)
            self.assertEqual(
                post["responses"]["200"]["content"]["application/json"]["schema"],
                {"$ref": "#/components/schemas/ImageGenerationResponse"},
            )
        self.assertNotIn("NativeStaticImageGenerationResponse", SCHEMAS)


class ModelsSchemaTests(unittest.TestCase):


    def test_paths_auth_and_deletion_denial_match_public_contract(self):
        self.assertEqual(
            DOCUMENT["security"],
            [{"bearerAuth": []}, {"apiKeyAuth": []}, {"googApiKeyAuth": []}],
        )
        schemes = DOCUMENT["components"]["securitySchemes"]
        self.assertEqual(schemes["apiKeyAuth"]["type"], "apiKey")
        self.assertEqual(schemes["apiKeyAuth"]["in"], "header")
        self.assertEqual(schemes["apiKeyAuth"]["name"], "x-api-key")
        self.assertEqual(schemes["googApiKeyAuth"]["type"], "apiKey")
        self.assertEqual(schemes["googApiKeyAuth"]["in"], "header")
        self.assertEqual(schemes["googApiKeyAuth"]["name"], "x-goog-api-key")
        paths = DOCUMENT["paths"]
        self.assertEqual(paths["/v1/models"]["get"]["responses"]["200"]["content"]
                         ["application/json"]["schema"]["$ref"], "#/components/schemas/ModelList")
        single = paths["/v1/models/{model}"]
        self.assertEqual(single["parameters"][0]["name"], "model")
        self.assertTrue(single["parameters"][0]["required"])
        self.assertEqual(single["get"]["responses"]["200"]["content"]
                         ["application/json"]["schema"]["$ref"], "#/components/schemas/Model")
        self.assertNotIn("200", single["delete"]["responses"])
        for method in (paths["/v1/models"]["get"], single["get"], single["delete"]):
            self.assertIn("401", method["responses"])
            self.assertIn("503", method["responses"])
        for status in ("403", "404"):
            self.assertIn(status, single["delete"]["responses"])
        capabilities = paths["/v1/morphiecore/capabilities"]["get"]
        self.assertEqual(capabilities["responses"]["200"]["content"]["application/json"]
                         ["schema"]["$ref"], "#/components/schemas/CapabilitySnapshot")
        self.assertIn("401", capabilities["responses"])
        self.assertIn("503", capabilities["responses"])
        case = {"feature": "response.reported.settings",
                "domain": "incidental_settings_without_safety",
                "treatment": "approved_adaptation",
                "rules": ["chat.omit-incidental-settings.v1"]}
        entry = {"model": "synthetic-model", "protocol": "chat_completions",
                 "delivery_modes": ["json", "sse"], "request": [],
                 "delivery": [case], "history": []}
        snapshot = {"object": "morphiecore.capabilities", "version": 1,
                    "scope": "gateway_contract", "coverage": "partial",
                    "unlisted": "not_assessed", "provider_effectiveness": "not_asserted",
                    "full_loop": "not_asserted", "data": [entry]}
        validator("CapabilitySnapshot").validate(snapshot)
        validator("CapabilitySnapshot").validate({**snapshot, "data": []})
        for changed in ({"full_loop": "supported"}, {"provider_effectiveness": "supported"},
                        {"data": [entry] * 257}, {"credential": "synthetic"}):
            self.assertFalse(validator("CapabilitySnapshot").is_valid({**snapshot, **changed}))
        check = validator("CapabilityCase")
        for changed in ({"rules": []}, {"treatment": "faithful"},
                        {"treatment": "unknown"}, {"body": "synthetic"}):
            self.assertFalse(check.is_valid({**case, **changed}))
        missing = {k: v for k, v in case.items() if k != "rules"}
        self.assertFalse(check.is_valid(missing))
        check.validate({**missing, "treatment": "rejected"})
        for response in ("Generation", "MessagesGeneration", "InteractionsGeneration"):
            self.assertEqual(DOCUMENT["components"]["responses"][response]["headers"]
                             ["X-MorphieCore-Adaptation"]["$ref"],
                             "#/components/headers/PossibleAdaptation")






class ResponsesSchemaTests(unittest.TestCase):
    def test_stateful_controls_and_resources_are_disabled(self):
        check = validator("ResponsesRequest")
        base = {"model": "synthetic", "input": "next"}
        check.validate(base)
        for store in (False, None):
            check.validate({**base, "store": store, "previous_response_id": None})
        for fields in ({"store": True}, {"store": "true"},
                       {"previous_response_id": "resp_mc_synthetic"},
                       {"previous_response_id": ""}, {"previous_response_id": 7},
                       {"background": True}, {"conversation": "remote-conversation"}):
            self.assertFalse(check.is_valid({**base, **fields}))
        self.assertFalse(SCHEMAS["ResponsesRequest"]["properties"]["store"]["default"])
        for path, method in (
            ("/v1/responses/{response_id}", "get"),
            ("/v1/responses/{response_id}", "delete"),
            ("/v1/responses/{response_id}/input_items", "get"),
        ):
            responses = DOCUMENT["paths"][path][method]["responses"]
            self.assertNotIn("200", responses)
            for status in ("400", "401", "405"):
                self.assertIn(status, responses)

    def test_summary_presence_and_invalid_carriers(self):
        check = validator("ResponsesRequest")
        base = {"model": "synthetic", "input": "hello"}
        check.validate(base)
        for reasoning in (None, {}):
            check.validate({**base, "reasoning": reasoning})
        for kind in ("function", "custom"):
            tool = {"type": kind, "name": "lookup"}
            check.validate({**base, "tools": [tool]})
            for field in ("async", "defer_loading"):
                for value in (False, True):
                    check.validate({**base, "tools": [{**tool, field: value}]})
                for value in (None, "false", 0):
                    self.assertFalse(check.is_valid(
                        {**base, "tools": [{**tool, field: value}]}
                    ))
        for field in ("summary", "generate_summary"):
            for value in (None, "auto", "concise", "detailed"):
                check.validate({**base, "reasoning": {field: value}})
            for value in (False, True, 0, "none", [], {}):
                with self.subTest(field=field, value=value):
                    self.assertFalse(
                        check.is_valid({**base, "reasoning": {field: value}})
                    )


class SpeechSchemaTests(unittest.TestCase):
    def test_request_controls_presence_and_deferred_branches(self):
        check = validator("SpeechRequest")
        request = {"model": "public-speech", "input": "你好", "voice": "alloy"}
        check.validate(request)
        for encoding in ("mp3", "opus", "aac", "flac", "wav", "pcm"):
            check.validate({**request, "response_format": encoding, "stream_format": "audio",
                            "instructions": "", "speed": 0.25})
        check.validate({**request, "stream_format": "sse", "speed": 4, "input": "你" * 4096})
        for field in ("model", "input", "voice"):
            changed = dict(request)
            del changed[field]
            self.assertFalse(check.is_valid(changed))
        for field in ("input", "voice", "instructions", "speed", "response_format", "stream_format"):
            self.assertFalse(check.is_valid({**request, field: None}))
        for controls in (
            {"voice": {"id": "voice_fixture"}}, {"voice": "alloy\n"},
            {"input": ""}, {"input": "你" * 4097}, {"instructions": "a" * 4097},
            {"stream_format": "invalid"}, {"speed": True}, {"speed": "1"},
            {"speed": 0.249}, {"speed": 4.001}, {"response_format": "pcm16"},
            {"stream": False}, {"provider": None}, {"_openbridge": {}},
        ):
            self.assertFalse(check.is_valid({**request, **controls}))

    def test_success_is_binary_or_sse_not_a_private_json_envelope(self):
        success = DOCUMENT["paths"]["/v1/audio/speech"]["post"]["responses"]["200"]
        self.assertNotIn("application/json", success["content"])
        self.assertIn("text/event-stream", success["content"])
        for media in ("application/octet-stream", "audio/mpeg", "audio/wav"):
            self.assertEqual(success["content"][media]["schema"]["format"], "binary")


class TranscriptionSchemaTests(unittest.TestCase):
    def test_single_file_json_branch(self):
        check = validator("TranscriptionRequest")
        request = {"model": "public-asr", "file": "synthetic-file"}
        check.validate(request)
        check.validate({**request, "language": "zh", "response_format": "json", "stream": True})
        check.validate({
            **request,
            "languages[]": ["en", "zh"],
            "keywords[]": ["MorphieCore"],
            "prompt": "",
            "temperature": 0,
            "response_format": "text",
        })
        for value in (
            {"model": "public-asr"}, {**request, "file": ""},
            {**request, "file": ["one", "two"]}, {**request, "language": None},
            {**request, "language": "en", "languages[]": ["en"]},
            {**request, "keywords[]": [""]},
            {**request, "response_format": "verbose_json"},
            {**request, "response_format": "text", "stream": True},
            {**request, "prompt": "a" * 4097}, {**request, "temperature": 1.1},
            {**request, "provider": {}}, {**request, "file_url": "https://example.invalid"},
        ):
            self.assertFalse(check.is_valid(value))
        post = DOCUMENT["paths"]["/v1/audio/transcriptions"]["post"]
        self.assertEqual(set(post["requestBody"]["content"]), {"multipart/form-data"})
        self.assertEqual(
            set(post["responses"]["200"]["content"]),
            {"application/json", "text/plain", "text/event-stream"},
        )

    def test_result_has_text_and_only_reported_duration(self):
        check = validator("TranscriptionResponse")
        check.validate({"text": ""})
        check.validate({"text": "Hi.", "usage": {"type": "duration", "seconds": 1}})
        check.validate({
            "text": "Hi.",
            "languages": [{"code": "en"}],
            "usage": {
                "type": "tokens",
                "input_tokens": 10,
                "output_tokens": 5,
                "total_tokens": 15,
                "input_token_details": {"audio_tokens": 8, "text_tokens": 2},
            },
        })
        for value in (
            {}, {"text": None}, {"text": "Hi.", "usage": None},
            {"text": "Hi.", "usage": {"type": "duration", "seconds": -1}},
            {"text": "Hi.", "usage": {"seconds": 1}},
            {"text": "Hi.", "languages": None},
            {"text": "Hi.", "language": "invented"},
            {"text": "Hi.", "_openbridge": {}},
        ):
            self.assertFalse(check.is_valid(value))


class InteractionsSchemaTests(unittest.TestCase):
    def test_stateless_constraints_error_envelope_and_enums(self):
        request = validator("InteractionsRequest")
        base = {"model": "synthetic", "input": "hello"}
        request.validate(base)
        request.validate({**base, "store": False, "background": False, "service_tier": "standard",
                          "generation_config": {"thinking_level": "medium", "thinking_summaries": "auto"},
                          "response_modalities": ["text"]})
        for invalid in (
            {"store": True},
            {"previous_interaction_id": "int_123"},
            {"background": True},
            {"continuation_token": "tok"},
            {"agent": "deep-research"},
            {"webhook_config": {"uris": ["https://example.invalid"]}},
            {"safety_settings": [{"category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_LOW_AND_ABOVE"}]},
            {"tools": [{"type": "google_search"}]},
            {"response_modalities": ["image"]},
        ):
            with self.subTest(invalid=invalid):
                self.assertFalse(request.is_valid({**base, **invalid}))
        err = validator("InteractionsError")
        err.validate({"error": {"code": "stateful_api_disabled", "message": "disabled"}})
        self.assertFalse(err.is_valid({"type": "error", "error": {"code": "x", "message": "y"}}))
        self.assertIn("googApiKeyAuth", DOCUMENT["components"]["securitySchemes"])
        self.assertIn("interactions", SCHEMAS["PreferredTextInterface"]["properties"]["protocol"]["enum"])
        self.assertIn("interactions", SCHEMAS["CapabilityEntry"]["properties"]["protocol"]["enum"])
        self.assertIn("interactions", SCHEMAS["TextGenerationInterface"]["properties"]["protocol"]["enum"])


if __name__ == "__main__":
    unittest.main()
