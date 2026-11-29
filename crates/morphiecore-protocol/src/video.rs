//! MorphieCore JSON video jobs and the selected OpenRouter text-to-video carrier.
use crate::semantic::task::video_generation::{AspectRatio, JobState, Resolution, TextToVideo};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid video contract")]
pub struct Invalid;

pub struct Request {
    pub model: String,
    pub task: TextToVideo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    model: String,
    prompt: String,
    duration: u8,
    resolution: Option<String>,
    aspect_ratio: Option<String>,
}

pub fn decode_request(bytes: &[u8]) -> Result<Request, Invalid> {
    let input: Input = serde_json::from_value(crate::json::decode(bytes).map_err(|_| Invalid)?)
        .map_err(|_| Invalid)?;
    if input.model.is_empty()
        || input.model.len() > 64
        || input.prompt.trim().is_empty()
        || input.prompt.len() > 4096
        || !(1..=8).contains(&input.duration)
    {
        return Err(Invalid);
    }
    Ok(Request {
        model: input.model,
        task: TextToVideo {
            prompt: input.prompt,
            seconds: input.duration,
            resolution: match input.resolution.as_deref() {
                None | Some("480p") => Resolution::P480,
                Some("720p") => Resolution::P720,
                _ => return Err(Invalid),
            },
            aspect_ratio: match input.aspect_ratio.as_deref() {
                None | Some("16:9") => AspectRatio::Landscape,
                Some("9:16") => AspectRatio::Portrait,
                Some("1:1") => AspectRatio::Square,
                _ => return Err(Invalid),
            },
        },
    })
}

pub fn openrouter_request(task: TextToVideo, model: &str) -> Value {
    json!({
        "model": model,
        "prompt": task.prompt,
        "duration": task.seconds,
        "resolution": match task.resolution {
            Resolution::P480 => "480p",
            Resolution::P720 => "720p",
        },
        "aspect_ratio": match task.aspect_ratio {
            AspectRatio::Landscape => "16:9",
            AspectRatio::Portrait => "9:16",
            AspectRatio::Square => "1:1",
        },
    })
}

/// An upstream ID is a single safe path segment, not a URL or a public identity.
pub struct UpstreamJob {
    pub id: String,
    pub state: JobState,
}

pub fn decode_openrouter_job(
    bytes: &[u8],
    expected_id: Option<&str>,
) -> Result<UpstreamJob, Invalid> {
    let value = crate::json::decode(bytes).map_err(|_| Invalid)?;
    let id = value["id"]
        .as_str()
        .filter(|id| {
            (1..=128).contains(&id.len())
                && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && expected_id.is_none_or(|expected| expected == *id)
        })
        .ok_or(Invalid)?;
    let state = match value["status"].as_str() {
        Some("pending") => JobState::Pending,
        Some("in_progress") => JobState::InProgress,
        Some("completed") => JobState::Completed,
        Some("failed") => JobState::Failed,
        Some("cancelled") => JobState::Cancelled,
        Some("expired") => JobState::Expired,
        _ => return Err(Invalid),
    };
    if value.get("error").is_some_and(|error| !error.is_null())
        && !matches!(
            state,
            JobState::Failed | JobState::Cancelled | JobState::Expired
        )
    {
        return Err(Invalid);
    }
    // URLs and native errors do not authorize destinations or reach clients.
    Ok(UpstreamJob {
        id: id.into(),
        state,
    })
}

pub fn job_response(id: &str, model: &str, state: JobState) -> Value {
    json!({
        "id":id,
        "object":"morphiecore.video",
        "model":model,
        "status":match state {
            JobState::Pending => "pending",
            JobState::InProgress => "in_progress",
            JobState::Completed => "completed",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
            JobState::Expired => "expired",
        }
    })
}
