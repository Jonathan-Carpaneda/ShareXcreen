pub mod host;
pub mod viewer;

pub use host::{CaptureTarget, HostCommand, HostConfig, HostEvent, HostSession};
pub use viewer::{ViewerConfig, ViewerEvent, ViewerFrame, ViewerSession};

pub const STREAM_TAG_VIDEO: u8 = 0x01;
pub const STREAM_TAG_AUDIO: u8 = 0x02;
