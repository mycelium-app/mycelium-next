//! What Chats and Workspaces share on Android: the phone's place in its network, how it joins
//! one, its notifications, and the window that shows an app once it has joined.

#[cfg(target_os = "android")]
mod app;
#[cfg(any(target_os = "android", test))]
mod buttons;
#[cfg(target_os = "android")]
mod join;
#[cfg(target_os = "android")]
mod native;
#[cfg(target_os = "android")]
mod place;
#[cfg(target_os = "android")]
mod share;
#[cfg(any(target_os = "android", test))]
mod standing;
#[cfg(target_os = "android")]
mod system;
#[cfg(any(target_os = "android", test))]
mod unasked;

#[cfg(target_os = "android")]
pub use app::{Program, run};
