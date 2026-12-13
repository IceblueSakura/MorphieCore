//! Small native diagnostic contracts, not gateway codecs or model capability claims.
use super::{Error, PROMPT, Protocol};
use morphiecore::{
    protocol::decision::{self, Native, gemini},
    semantic::{
        task::decision::{Disposition, Evidence, MAX_TEXT_BYTES, Question, QuestionKind, Request},
        value::{JsonLimits, Text, parse_json},
    },
    transport::sse::SseDecoder,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DECISION_EVIDENCE: &str = "The package arrived with a broken screen.";
const DECISION_INSTRUCTIONS: &str = "Was the item damaged on arrival?";
const DECISION_ID: &str = "damaged";

pub(super) struct Prepared {
    pub body: Value,
    expectation: Expectation,
}

enum Expectation {
    Chat,
    Responses,
    Siwc,
    Messages,
    Interactions,
    Native(Native, decision::Expectation),
    Gemini(gemini::Expectation),
}

fn predicate(evidence: fn(Text) -> Evidence) -> Result<Request, Error> {
    let text = |value| Text::new(value, "diagnostic", MAX_TEXT_BYTES).map_err(|_| Error::Invalid);
    let question = Question::new(
        Some(DECISION_ID.into()),
        Some(text(DECISION_INSTRUCTIONS)?),
        QuestionKind::Predicate { criteria: None },
    )
    .map_err(|_| Error::Invalid)?;
    Request::new(evidence(text(DECISION_EVIDENCE)?), vec![question]).map_err(|_| Error::Invalid)
}

pub(super) fn prepare(protocol: Protocol, model: &str, siwc: bool) -> Result<Prepared, Error> {
    let (body, expectation) = match protocol {
        Protocol::OpenaiChat => (
            json!({"model":model,"messages":[{"role":"user","content":PROMPT}],"stream":false}),
            Expectation::Chat,
        ),
        Protocol::OpenaiResponses => (
            json!({"model":model,"input":[{"role":"user","content":PROMPT}],"store":false,"stream":siwc}),
            if siwc {
                Expectation::Siwc
            } else {
                Expectation::Responses
            },
        ),
        Protocol::Anthropic => {
            // Messages requires max_tokens; other protocols retain their upstream defaults.
            (
                json!({"model":model,"messages":[{"role":"user","content":PROMPT}],"max_tokens":1024,"stream":false}),
                Expectation::Messages,
            )
        }
        Protocol::Google => (
            json!({"model":model,"input":PROMPT,"store":false,"stream":false}),
            Expectation::Interactions,
        ),
        Protocol::OpenaiDecisions | Protocol::TypesafeSystemOne => {
            let (native, request) = if protocol == Protocol::OpenaiDecisions {
                (Native::OpenAi, predicate(Evidence::HistoryUserText)?)
            } else {
                (Native::SystemOne, predicate(Evidence::StateText)?)
            };
            let prepared = native.prepare(request, model).map_err(|_| Error::Invalid)?;
            (
                prepared.body,
                Expectation::Native(native, prepared.expectation),
            )
        }
        Protocol::GoogleDecisions => {
            let prepared = gemini::prepare(predicate(Evidence::StateText)?, model)
                .map_err(|_| Error::Invalid)?;
            (prepared.body, Expectation::Gemini(prepared.expectation))
        }
    };
    Ok(Prepared { body, expectation })
}
pub(super) fn decode(bytes: &[u8]) -> Result<Value, Error> {
    parse_json(bytes, JsonLimits::ENVELOPE).map_err(|_| Error::Response)
}
fn string(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or(Error::Response)
}
fn array(value: &Value) -> Result<&Vec<Value>, Error> {
    value.as_array().ok_or(Error::Response)
}
fn no_error(value: &Value) -> Result<(), Error> {
    if !value.is_object() || value.get("error").is_some_and(|v| !v.is_null()) {
        return Err(Error::Response);
    }
    Ok(())
}
fn static_response(bytes: &[u8]) -> Result<Value, Error> {
    let value = decode(bytes)?;
    no_error(&value)?;
    Ok(value)
}
fn text_parts(parts: &[Value], kind: &str) -> Result<usize, Error> {
    let mut bytes = 0;
    for part in parts {
        if part["type"].as_str() == Some(kind) {
            bytes += part["text"].as_str().ok_or(Error::Response)?.len();
        }
    }
    Ok(bytes)
}
fn message_text(item: &Value) -> Result<Vec<&str>, Error> {
    if item["role"] != "assistant" || item.get("status").is_some_and(|v| v != "completed") {
        return Err(Error::Incomplete);
    }
    array(&item["content"])?
        .iter()
        .filter(|part| part["type"] == "output_text")
        .map(|part| part["text"].as_str().ok_or(Error::Response))
        .collect()
}

struct ClosedMessage {
    index: Option<u64>,
    text: Vec<String>,
}

fn completed_response(
    value: &Value,
    mut closed: BTreeMap<String, ClosedMessage>,
) -> Result<usize, Error> {
    no_error(value)?;
    if value["status"] != "completed" {
        return Err(Error::Incomplete);
    }
    let output = array(&value["output"])?;
    // SIWC may omit the entire event-owned summary, never rewrite a closed message.
    if output.is_empty() {
        return Ok(closed
            .values()
            .flat_map(|message| &message.text)
            .map(String::len)
            .sum());
    }
    let check_closed = !closed.is_empty();
    let mut bytes = 0;
    for (index, item) in output.iter().enumerate() {
        if item["type"] == "message" {
            let text = message_text(item)?;
            if check_closed {
                let message = closed.remove(string(&item["id"])?).ok_or(Error::Response)?;
                if message.index.is_some_and(|i| i != index as u64) || message.text != text {
                    return Err(Error::Response);
                }
            }
            bytes += text.iter().map(|s| s.len()).sum::<usize>();
        }
    }
    if !closed.is_empty() {
        return Err(Error::Response);
    }
    Ok(bytes)
}
fn completion(bytes: usize) -> Result<Value, Error> {
    if bytes == 0 {
        return Err(Error::Incomplete);
    }
    Ok(json!({"completed":true,"text_bytes":bytes}))
}
impl Prepared {
    pub fn streaming(&self) -> bool {
        matches!(self.expectation, Expectation::Siwc)
    }

    pub fn complete(self, bytes: &[u8]) -> Result<Value, Error> {
        let text_bytes = match self.expectation {
            Expectation::Siwc => return responses_stream(bytes),
            Expectation::Native(native, expected) => {
                let delivery = expected
                    .complete(bytes, "diagnostic")
                    .map_err(|_| Error::Response)?;
                let kind = match native {
                    Native::OpenAi if delivery["answers"][0]["type"] != "predicate" => {
                        return Err(Error::Response);
                    }
                    Native::OpenAi => "predicate",
                    Native::SystemOne => "noul",
                };
                return Ok(json!({"completed":true,"answers":1,"type":kind}));
            }
            Expectation::Gemini(expected) => {
                let result = expected.complete(bytes).map_err(|_| Error::Response)?;
                if !matches!(result.disposition, Disposition::Evaluated(_)) {
                    return Err(Error::Response);
                }
                return Ok(json!({"completed":true,"answers":1,"type":"noul"}));
            }
            Expectation::Chat => {
                let value = static_response(bytes)?;
                let choices = array(&value["choices"])?;
                if choices.len() != 1 || choices[0]["finish_reason"] != "stop" {
                    return Err(Error::Incomplete);
                }
                let message = &choices[0]["message"];
                if message["role"] != "assistant" {
                    return Err(Error::Response);
                }
                message["content"].as_str().ok_or(Error::Incomplete)?.len()
            }
            Expectation::Responses => completed_response(&decode(bytes)?, BTreeMap::new())?,
            Expectation::Messages => {
                let value = static_response(bytes)?;
                if value["type"] != "message" || value["role"] != "assistant" {
                    return Err(Error::Response);
                }
                if value["stop_reason"] != "end_turn" {
                    return Err(Error::Incomplete);
                }
                text_parts(array(&value["content"])?, "text")?
            }
            Expectation::Interactions => {
                let value = static_response(bytes)?;
                if value["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty())
                {
                    return Err(Error::Response);
                }
                if value["status"] != "completed" {
                    return Err(Error::Incomplete);
                }
                let mut bytes = 0;
                for step in array(&value["steps"])? {
                    match step["type"].as_str() {
                        Some("thought") => continue,
                        Some("model_output") => {
                            bytes += text_parts(array(&step["content"])?, "text")?;
                        }
                        _ => {}
                    }
                }
                bytes
            }
        };
        completion(text_bytes)
    }
}
pub(super) fn responses_stream(bytes: &[u8]) -> Result<Value, Error> {
    let mut decoder = SseDecoder::new(1 << 20);
    let mut completed = None;
    let mut closed = BTreeMap::new();
    let mut done = false;
    let mut count = 0;
    // Bound the number of framed events retained at once, even for one large HTTP chunk.
    for chunk in bytes.chunks(8192) {
        for event in decoder.push(chunk).map_err(|_| Error::Response)? {
            count += 1;
            if count > 10000 {
                return Err(Error::Limit);
            }
            if event.data().is_empty() && event.event().is_none() {
                continue;
            }
            if event.data() == "[DONE]"
                && completed.is_some()
                && !done
                && matches!(event.event(), None | Some("" | "message"))
            {
                done = true;
                continue;
            }
            if completed.is_some() || done {
                return Err(Error::Response);
            }
            let value = decode(event.data().as_bytes())?;
            let kind = value["type"].as_str().ok_or(Error::Response)?;
            if event.event().is_some_and(|name| name != kind) {
                return Err(Error::Response);
            }
            match kind {
                "error" | "response.failed" => {
                    let (event, error) = if kind == "response.failed" {
                        ("response.failed", &value["response"]["error"])
                    } else {
                        ("error", &value)
                    };
                    let source = morphiecore::protocol::failure::SourceFailureEvidence::http(
                        500,
                        error.to_string().as_bytes(),
                        morphiecore::protocol::failure::Observation::Complete,
                    );
                    return Err(Error::Reported {
                        event,
                        code: source.code.or(source.error_type).or(source.canonical),
                    });
                }
                "response.incomplete" => return Err(Error::Incomplete),
                "response.output_item.done" if value["item"]["type"] == "message" => {
                    let item = &value["item"];
                    let id = string(&item["id"])?;
                    let index = value
                        .get("output_index")
                        .map(|i| i.as_u64().ok_or(Error::Response))
                        .transpose()?;
                    let text = message_text(item)?.into_iter().map(str::to_owned).collect();
                    if closed
                        .insert(id.to_owned(), ClosedMessage { index, text })
                        .is_some()
                    {
                        return Err(Error::Response);
                    }
                }
                "response.completed" => {
                    completed = Some(completed_response(
                        &value["response"],
                        std::mem::take(&mut closed),
                    )?);
                }
                _ if kind.starts_with("response.") => {}
                _ => return Err(Error::Response),
            }
        }
    }
    decoder.finish_strict().map_err(|_| Error::Response)?;
    completion(completed.ok_or(Error::Incomplete)?)
}
