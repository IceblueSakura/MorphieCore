//! MorphieCore JSON video jobs and selected upstream text-to-video carriers.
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
        "aspect_ratio": ratio(task.aspect_ratio),
    })
}

pub fn token_plan_request(task: TextToVideo, model: &str) -> Value {
    json!({
        "model": model,
        "input": {"prompt": task.prompt},
        "parameters": {
            "duration": task.seconds,
            "resolution": match task.resolution {
                Resolution::P480 => "480P",
                Resolution::P720 => "720P",
            },
            "ratio": ratio(task.aspect_ratio),
        },
    })
}

fn ratio(ratio: AspectRatio) -> &'static str {
    match ratio {
        AspectRatio::Landscape => "16:9",
        AspectRatio::Portrait => "9:16",
        AspectRatio::Square => "1:1",
    }
}

/// An upstream ID is a single safe path segment, not a URL or a public identity.
pub struct UpstreamJob {
    pub id: String,
    pub state: JobState,
    /// Inert observation; only the trusted artifact transport can admit it.
    pub artifact_url: Option<String>,
}

pub fn valid_job_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn job_id(value: &Value, expected_id: Option<&str>) -> Result<String, Invalid> {
    value
        .as_str()
        .filter(|id| valid_job_id(id) && expected_id.is_none_or(|expected| expected == *id))
        .map(str::to_owned)
        .ok_or(Invalid)
}

pub fn decode_openrouter_job(
    bytes: &[u8],
    expected_id: Option<&str>,
) -> Result<UpstreamJob, Invalid> {
    let value = crate::json::decode(bytes).map_err(|_| Invalid)?;
    let id = job_id(&value["id"], expected_id)?;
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
        id,
        state,
        artifact_url: None,
    })
}

pub fn decode_token_plan_job(
    bytes: &[u8],
    expected_id: Option<&str>,
) -> Result<UpstreamJob, Invalid> {
    let result = crate::json::decode(bytes).map_err(|_| Invalid)?;
    let output = &result["output"];
    let id = job_id(&output["task_id"], expected_id)?;
    let state = match output["task_status"].as_str() {
        Some("PENDING") => JobState::Pending,
        Some("RUNNING") => JobState::InProgress,
        Some("SUCCEEDED") => JobState::Completed,
        Some("FAILED") => JobState::Failed,
        Some("CANCELED") => JobState::Cancelled,
        // UNKNOWN does not identify which terminal, if any, occurred.
        _ => return Err(Invalid),
    };
    if !matches!(state, JobState::Failed | JobState::Cancelled)
        && [&result["code"], &output["code"]]
            .into_iter()
            .any(|code| !code.is_null())
    {
        return Err(Invalid);
    }
    let artifact_url = match (state, &output["video_url"]) {
        (JobState::Completed, Value::String(url)) if (1..=4096).contains(&url.len()) => {
            Some(url.clone())
        }
        (JobState::Completed, _) => return Err(Invalid),
        (_, Value::Null) => None,
        _ => return Err(Invalid),
    };
    Ok(UpstreamJob {
        id,
        state,
        artifact_url,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_plan_terminal_outcomes_require_matching_jobs_and_do_not_infer_expiry() {
        let observed = decode_token_plan_job(br#"{"output":{"task_id":"job-1","task_status":"FAILED","code":"DataInspectionFailed"}}"#, Some("job-1")).unwrap();
        assert_eq!(observed.state, JobState::Failed);
        assert!(observed.artifact_url.is_none());
        for invalid in [
            r#"{"output":{"task_id":"job-2","task_status":"FAILED"}}"#,
            r#"{"output":{"task_id":"job-1","task_status":"UNKNOWN"}}"#,
            r#"{"output":{"task_id":"job-1","task_status":"SUCCEEDED"}}"#,
            r#"{"code":"InvalidParameter","output":{"task_id":"job-1","task_status":"RUNNING"}}"#,
        ] {
            assert!(decode_token_plan_job(invalid.as_bytes(), Some("job-1")).is_err());
        }
    }
}
