//! (`api-tts-deepgram-voices`, `audio-transcriptions`, `audio-voices`,
//! `elevenlabs-voices`, `tts-providers`, `tts-voices`, `video-core`,
//! `video-generations`, `video-providers`, `video-status`,
//! semantics now come from the shared `js-values` crate.
//!
//! IO (upstream fetch, `Intl.DisplayNames`, DB lookups, executor
//! processes, `Response` construction) stays JS-side: handler stubs are
//! documented in the owning module. The three video CORS route pairs
//! were identical ports and appear once each as `*_cors` submodules.

#![forbid(unsafe_code)]

pub mod tts;
pub mod video;
pub mod voices;
