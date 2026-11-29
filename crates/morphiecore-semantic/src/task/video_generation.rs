//! A text-driven video job and its observed lifecycle, independent of wire IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    P480,
    P720,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AspectRatio {
    Landscape,
    Portrait,
    Square,
}

#[derive(Debug, Eq, PartialEq)]
pub struct TextToVideo {
    pub prompt: String,
    pub seconds: u8,
    pub resolution: Resolution,
    pub aspect_ratio: AspectRatio,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobState {
    Pending,
    InProgress,
    Completed,
    Failed,
    Cancelled,
    Expired,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::InProgress)
    }
}
