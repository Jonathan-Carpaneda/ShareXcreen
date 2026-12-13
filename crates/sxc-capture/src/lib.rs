pub mod dxgi;
pub mod hdr;
pub mod monitors;
pub mod synthetic;
pub mod window;

pub use dxgi::{is_monitor_hdr, CapturedFrame, DxgiCapturer, GpuCapturedFrame, ScreenCaptureSource};
pub use monitors::{enumerate_monitors, MonitorInfo};
pub use synthetic::TestPatternCapturer;
pub use window::{enumerate_windows, WindowCapturer, WindowInfo};
