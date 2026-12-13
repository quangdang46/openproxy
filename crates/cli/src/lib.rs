//! (`cli-api`, `cli-cmd-connectTools`, `cli-cmd-show`, `cli-cmd-xaiVideo`,
//! `cli-hooks`, `cli-menus`, `cli-terminal-ui`, `cli-utils`) into one
//! come from the shared `js-values` crate.
//!
//! IO seams are injectable (menus/terminal take a `MenuIo`, `show`
//! reads tool configs under an explicit home); non-TTY menu behavior
//! matches the oracle (`selectMenu` resolves -1). Where the former crates had both a wire engine and
//! a typed wrapper, the engine is kept under a `*_value` name and the
//! typed wrapper keeps the plain name.

pub mod api;
pub mod commands;
pub mod connect;
pub mod hooks;
pub mod menus;
pub mod pinned;
pub mod show;
pub mod terminal;
pub mod utils;
pub mod xai_video;
