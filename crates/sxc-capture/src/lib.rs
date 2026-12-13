pub mod dxgi;
pub mod hdr;
pub mod monitors;
pub mod pacer;
pub mod synthetic;
pub mod window;

pub use dxgi::{is_monitor_hdr, DxgiCapturer, CapturedFrame, GpuCapturedFrame, ScreenCaptureSource};
pub use monitors::{enumerate_monitors, MonitorInfo};
pub use pacer::HighResFramePacer;
pub use synthetic::TestPatternCapturer;
pub use window::{enumerate_windows, WindowCapturer, WindowInfo};
