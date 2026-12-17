//! Headless Chromium rendering: discovery, CDP client, tab pool and the
//! SOCKS5 guard proxy that confines all browser traffic to the policy.

pub mod cdp;
pub mod discover;
pub mod pool;
pub mod socks;

pub use pool::{BrowserConfig, BrowserPool, NO_BROWSER_MESSAGE, RenderRequest, RenderedPage};
