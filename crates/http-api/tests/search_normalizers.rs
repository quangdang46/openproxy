//! Per-provider tests for `normalize_search_response` (pub fn in
//! `search.rs`; the `search_normalizers` module is pub(crate)).
//! Fixtures use exactly the field names each normalizer in
//! `search_normalizers.rs` reads.
//!
//! Canonical provider ids in the dispatcher (`lookup`): brave is
//! "brave-search", google_pse is "google-pse", search_api is "searchapi";
//! the task-listed names ("brave", "google_pse", "search_api") are not
//! registered and fall through to the unknown-provider empty result.

use openproxy_http_api::search::normalize_search_response;
use serde_json::{Value, json};

fn run(provider: &str, data: Value) -> Value {
    normalize_search_response(json!(provider), data, json!("q"), json!("web"))
        .expect("normalizer should not error on well-formed fixture")
}

fn assert_results(out: &Value, citation_provider: &str, expected: &[(&str, &str)]) {
    let results = out["results"].as_array().expect("results array");
    assert_eq!(results.len(), expected.len(), "result count: {out}");
    for (i, (title, url)) in expected.iter().enumerate() {
        assert_eq!(results[i]["title"], json!(title), "title[{i}]");
        assert_eq!(results[i]["url"], json!(url), "url[{i}]");
        assert_eq!(results[i]["position"], json!(i + 1), "position[{i}]");
        assert_eq!(
            results[i]["citation"]["provider"],
            json!(citation_provider),
            "citation.provider[{i}]"
        );
        assert_eq!(results[i]["citation"]["rank"], json!(i + 1), "rank[{i}]");
        // retrieved_at is wall-clock derived; only pin its shape.
        assert!(
            results[i]["citation"]["retrieved_at"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "retrieved_at[{i}] present"
        );
    }
}

#[test]
fn serper_maps_organic() {
    let out = run(
        "serper",
        json!({
            "organic": [
                {"title": "S One", "link": "https://www.example.com/a?x=1", "snippet": "snip a", "date": "2024-01-01"},
                {"title": "S Two", "link": "https://example.com/b", "description": "snip b", "date": "2024-01-02"}
            ],
            "searchParameters": {"totalResults": 42}
        }),
    );
    assert_results(
        &out,
        "serper",
        &[
            ("S One", "https://www.example.com/a?x=1"),
            ("S Two", "https://example.com/b"),
        ],
    );
    assert_eq!(out["totalResults"], json!(42));
    assert_eq!(out["results"][0]["snippet"], json!("snip a"));
    assert_eq!(out["results"][1]["snippet"], json!("snip b"));
    assert_eq!(out["results"][0]["display_url"], json!("example.com/a"));
}

#[test]
fn brave_maps_web_results() {
    let out = run(
        "brave-search",
        json!({
            "web": {
                "results": [
                    {"title": "B One", "url": "https://brave.example/1", "description": "bd 1", "page_age": "2024-02-01", "meta_url": {"favicon": "https://brave.example/f.ico"}},
                    {"title": "B Two", "url": "https://brave.example/2", "description": "bd 2", "age": "2024-02-02"}
                ],
                "totalCount": 7
            }
        }),
    );
    assert_results(
        &out,
        "brave-search",
        &[
            ("B One", "https://brave.example/1"),
            ("B Two", "https://brave.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(7));
    assert_eq!(out["results"][0]["snippet"], json!("bd 1"));
    assert_eq!(out["results"][0]["published_at"], json!("2024-02-01"));
    assert_eq!(out["results"][1]["published_at"], json!("2024-02-02"));
    assert_eq!(
        out["results"][0]["favicon_url"],
        json!("https://brave.example/f.ico")
    );
}

#[test]
fn perplexity_maps_results() {
    let out = run(
        "perplexity",
        json!({
            "results": [
                {"title": "P One", "url": "https://pplx.example/1", "snippet": "ps 1", "date": "2024-03-01"},
                {"title": "P Two", "url": "https://pplx.example/2", "snippet": "ps 2", "last_updated": "2024-03-02"}
            ]
        }),
    );
    assert_results(
        &out,
        "perplexity",
        &[
            ("P One", "https://pplx.example/1"),
            ("P Two", "https://pplx.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(2));
    assert_eq!(out["results"][0]["snippet"], json!("ps 1"));
    assert_eq!(out["results"][1]["published_at"], json!("2024-03-02"));
}

#[test]
fn exa_maps_results_with_highlight_snippet() {
    let out = run(
        "exa",
        json!({
            "results": [
                {"title": "E One", "url": "https://exa.example/1", "highlights": ["hl 1"], "score": 0.5, "publishedDate": "2024-04-01", "favicon": "https://exa.example/f.ico", "author": "Ann", "image": "https://exa.example/i.png", "text": "full text 1"},
                {"title": "E Two", "url": "https://exa.example/2", "text": "full text 2 only"}
            ]
        }),
    );
    assert_results(
        &out,
        "exa",
        &[
            ("E One", "https://exa.example/1"),
            ("E Two", "https://exa.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(2));
    assert_eq!(out["results"][0]["snippet"], json!("hl 1"));
    assert_eq!(out["results"][1]["snippet"], json!("full text 2 only"));
    assert_eq!(out["results"][0]["score"], json!(0.5));
    assert_eq!(out["results"][0]["metadata"]["author"], json!("Ann"));
    assert_eq!(
        out["results"][0]["metadata"]["image_url"],
        json!("https://exa.example/i.png")
    );
}

#[test]
fn tavily_maps_results() {
    let out = run(
        "tavily",
        json!({
            "results": [
                {"title": "T One", "url": "https://tav.example/1", "content": "tc 1", "score": 0.9, "published_date": "2024-05-01", "raw_content": "raw 1"},
                {"title": "T Two", "url": "https://tav.example/2", "content": "tc 2", "score": 0.1}
            ]
        }),
    );
    assert_results(
        &out,
        "tavily",
        &[
            ("T One", "https://tav.example/1"),
            ("T Two", "https://tav.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(2));
    assert_eq!(out["results"][0]["snippet"], json!("tc 1"));
    assert_eq!(out["results"][0]["published_at"], json!("2024-05-01"));
    assert_eq!(out["results"][0]["content"]["text"], json!("raw 1"));
}

#[test]
fn tinyfish_maps_results() {
    let out = run(
        "tinyfish",
        json!({
            "results": [
                {"title": "TF One", "url": "https://tf.example/1", "snippet": "tfs 1", "date": "2024-06-01", "publisher": "Pub A", "authors": ["Ann", "Bob"]},
                {"title": "TF Two", "url": "https://tf.example/2", "snippet": "tfs 2"}
            ],
            "total_results": 9
        }),
    );
    assert_results(
        &out,
        "tinyfish",
        &[
            ("TF One", "https://tf.example/1"),
            ("TF Two", "https://tf.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(9));
    assert_eq!(out["results"][0]["metadata"]["author"], json!("Ann, Bob"));
    assert_eq!(out["results"][0]["metadata"]["source_type"], json!("Pub A"));
    assert_eq!(out["results"][0]["published_at"], json!("2024-06-01"));
}

#[test]
fn google_pse_maps_items() {
    let out = run(
        "google-pse",
        json!({
            "items": [
                {"title": "G One", "link": "https://g.example/1", "snippet": "gs 1", "pagemap": {"cse_image": [{"src": "https://g.example/img.png"}]}},
                {"title": "G Two", "link": "https://g.example/2", "snippet": "gs 2"}
            ],
            "searchInformation": {"totalResults": "42"}
        }),
    );
    assert_results(
        &out,
        "google-pse",
        &[
            ("G One", "https://g.example/1"),
            ("G Two", "https://g.example/2"),
        ],
    );
    // String totalResults is converted to a number by the normalizer.
    assert_eq!(out["totalResults"], json!(42));
    assert_eq!(
        out["results"][0]["metadata"]["image_url"],
        json!("https://g.example/img.png")
    );
}

#[test]
fn linkup_maps_results_by_name() {
    let out = run(
        "linkup",
        json!({
            "results": [
                {"name": "L One", "url": "https://linkup.example/1", "content": "lc 1", "type": "web", "image_url": "https://linkup.example/i.png"},
                {"title": "L Two", "url": "https://linkup.example/2", "snippet": "ls 2"}
            ]
        }),
    );
    assert_results(
        &out,
        "linkup",
        &[
            ("L One", "https://linkup.example/1"),
            ("L Two", "https://linkup.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(2));
    assert_eq!(out["results"][0]["snippet"], json!("lc 1"));
    assert_eq!(out["results"][0]["metadata"]["source_type"], json!("web"));
    assert_eq!(out["results"][1]["snippet"], json!("ls 2"));
}

#[test]
fn search_api_maps_organic_results() {
    let out = run(
        "searchapi",
        json!({
            "organic_results": [
                {"title": "SA One", "link": "https://sa.example/1", "snippet": "sas 1", "date": "2024-07-01", "favicon": "https://sa.example/f.ico", "source": "Source A", "thumbnail": "https://sa.example/t.png"},
                {"title": "SA Two", "link": "https://sa.example/2", "description": "sas 2"}
            ],
            "search_information": {"total_results": 11}
        }),
    );
    assert_results(
        &out,
        "searchapi",
        &[
            ("SA One", "https://sa.example/1"),
            ("SA Two", "https://sa.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(11));
    assert_eq!(out["results"][0]["snippet"], json!("sas 1"));
    assert_eq!(out["results"][1]["snippet"], json!("sas 2"));
    assert_eq!(out["results"][0]["metadata"]["author"], json!("Source A"));
    assert_eq!(
        out["results"][0]["metadata"]["image_url"],
        json!("https://sa.example/t.png")
    );
}

#[test]
fn youcom_maps_web_section() {
    let out = run(
        "youcom",
        json!({
            "results": {
                "web": [
                    {"title": "Y One", "url": "https://you.example/1", "snippets": ["ys 1", "ys extra"], "page_age": "2024-08-01", "favicon_url": "https://you.example/f.ico", "thumbnail_url": "https://you.example/t.png", "description": "yd 1"},
                    {"title": "Y Two", "url": "https://you.example/2", "description": "yd 2 only"}
                ]
            }
        }),
    );
    assert_results(
        &out,
        "youcom",
        &[
            ("Y One", "https://you.example/1"),
            ("Y Two", "https://you.example/2"),
        ],
    );
    assert_eq!(out["totalResults"], json!(2));
    // First string snippet wins; description is the fallback.
    assert_eq!(out["results"][0]["snippet"], json!("ys 1"));
    assert_eq!(out["results"][1]["snippet"], json!("yd 2 only"));
    assert_eq!(out["results"][0]["metadata"]["source_type"], json!("web"));
    assert_eq!(
        out["results"][0]["metadata"]["image_url"],
        json!("https://you.example/t.png")
    );
}

#[test]
fn unknown_provider_returns_empty() {
    let out = run(
        "no-such-provider",
        json!({"results": [{"title": "X", "url": "https://x.example/"}]}),
    );
    assert_eq!(out, json!({"results": [], "totalResults": null}));
}

#[test]
fn task_listed_alias_ids_are_unregistered() {
    // "brave", "google_pse", "search_api" are not dispatcher keys
    // (canonical: "brave-search", "google-pse", "searchapi"), so they
    // hit the unknown-provider fallthrough.
    for alias in ["brave", "google_pse", "search_api"] {
        let out = run(
            alias,
            json!({"results": [], "items": [], "organic_results": []}),
        );
        assert_eq!(
            out,
            json!({"results": [], "totalResults": null}),
            "alias {alias}"
        );
    }
}

#[test]
fn malformed_data_never_panics() {
    // (provider, totalResults when data is null and the call succeeds)
    // Normalizers that read `data.<field>` directly throw the JS TypeError
    // on null (`prop` on null) -> Err(String); those using `data?.<field>`
    // (`prop_opt`) yield an empty result.
    let cases: &[(&str, Option<Value>)] = &[
        ("serper", None),
        ("brave-search", None),
        ("perplexity", None),
        ("exa", None),
        ("tavily", None),
        ("google-pse", None),
        ("searchapi", None),
        ("tinyfish", Some(json!(null))),
        ("linkup", Some(json!(0))),
        ("youcom", Some(json!(0))),
        ("no-such-provider", Some(json!(null))),
    ];
    for (provider, null_total) in cases {
        for (label, data) in [
            ("null", json!(null)),
            ("string", json!("oops")),
            ("number", json!(42)),
        ] {
            let out = normalize_search_response(json!(provider), data, json!("q"), json!("web"));
            match (label, null_total) {
                ("null", None) => {
                    let err = out.expect_err("null data should error for this provider");
                    assert!(err.contains("TypeError"), "{provider}: {err}");
                }
                ("null", Some(total)) => {
                    let out = out.expect("null data should be an empty result");
                    assert_eq!(out["results"], json!([]), "{provider} null results");
                    assert_eq!(&out["totalResults"], total, "{provider} null total");
                }
                _ => {
                    // String / number receivers read as undefined fields:
                    // every normalizer yields an empty result, never a panic.
                    let out = out.expect("string/number data should be an empty result");
                    assert_eq!(out["results"], json!([]), "{provider} {label} results");
                }
            }
        }
    }
}
