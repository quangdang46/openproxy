//! Typed unit tests for context-marker stripping.

use modelmarkers_rs::{ContextMarker, StrippedModel, strip_model_context_marker as strip};

fn stripped(model: &str) -> StrippedModel {
    strip(model)
}

#[test]
fn plain_model_passes_through_untrimmed() {
    // No marker → the ORIGINAL string is returned, whitespace included.
    let r = stripped("  claude-opus-5  ");
    assert_eq!(r.model, "  claude-opus-5  ");
    assert_eq!(r.context_marker, None);
}

#[test]
fn marker_is_stripped_case_insensitively() {
    for name in [
        "claude-opus-5[1m]",
        "claude-opus-5[1M]",
        "claude-opus-5[1m]",
    ] {
        let r = stripped(name);
        assert_eq!(r.model, "claude-opus-5", "input {name:?}");
        assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
        assert_eq!(r.context_marker.unwrap().as_str(), "1m");
    }
}

#[test]
fn surrounding_whitespace_is_trimmed_for_the_match_only() {
    // Trimmed copy matches → result is trimmed-minus-marker.
    let r = stripped("  claude-opus-5[1m]  ");
    assert_eq!(r.model, "claude-opus-5");
    assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
}

#[test]
fn space_before_marker_is_preserved() {
    // "x [1m]" → trimmed "x [1m]" minus 4-char suffix → "x " (trailing space kept).
    let r = stripped("x [1m]");
    assert_eq!(r.model, "x ");
    assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
}

#[test]
fn marker_only_yields_empty_model() {
    let r = stripped("[1m]");
    assert_eq!(r.model, "");
    assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
}

#[test]
fn non_marker_brackets_are_untouched() {
    for name in ["model[2m]", "model[1m", "model1m]", "model[1m]x"] {
        let r = stripped(name);
        assert_eq!(r.context_marker, None, "input {name:?}");
        assert_eq!(r.model, name);
    }
    // "[1m][1m]" DOES end with the marker → strips one suffix only.
    let r = stripped("[1m][1m]");
    assert_eq!(r.model, "[1m]");
    assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
}

#[test]
fn unicode_model_names_work() {
    let r = stripped("claude-[1m]");
    assert_eq!(r.model, "claude-");
    assert_eq!(r.context_marker, Some(ContextMarker::Context1m));
}
