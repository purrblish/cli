use std::{
    collections::BTreeMap,
    io::Read,
    sync::{Arc, Mutex},
};

use purrpush::{Options, Summary, push};
use serde_json::json;
use tiny_http::{Header, Method, Response};

/// Paths and their contents.
type Files<'a> = &'a [(&'a str, &'a str)];

const HEADERS: &str = "purrblish.headers.json";
const REDIRECTS: &str = "purrblish.redirects.json";

struct Outcome {
    result: anyhow::Result<Summary>,
    uploads: Vec<String>,
    sent: BTreeMap<String, Vec<u8>>,
}

/// Pushes a directory of the `local` files to a server that claims to have
/// the `deployed` ones as revision `r0`, with the rules files as its rules.
/// This... is kinda all a bit ugly, but I have to simulate some kind of server
/// and I won't really want to have a test-dependency on the actual server code
/// so for now, this is good enough.
fn run(options: Options, local: Files, deployed: Option<Files>) -> Outcome {
    let source = tempfile::tempdir().unwrap();
    for (path, contents) in local {
        let path = source.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    let state = deployed.map(|deployed| {
        let mut state = json!({ "revision": "r0", "headers": {}, "redirects": [], "files": {} });
        for &(path, contents) in deployed {
            match path {
                HEADERS => state["headers"] = serde_json::from_str(contents).unwrap(),
                REDIRECTS => state["redirects"] = serde_json::from_str(contents).unwrap(),
                _ => {
                    let hash = blake3::hash(contents.as_bytes()).to_hex();
                    state["files"][path] = json!({ "hash": hash.as_str() });
                }
            }
        }
        state.to_string()
    });

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new((Vec::new(), BTreeMap::new())));
    let recorded = Arc::clone(&seen);
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let header = |name: &'static str| {
                let mut headers = request.headers().iter();
                let header = headers.find(|header| header.field.equiv(name));
                header.map(|header| header.value.to_string())
            };
            let revision = header("if-match").unwrap_or_default();
            let method = request.method().clone();

            let (uploads, sent) = &mut *recorded.lock().unwrap();
            let (status, body) = match (&method, request.url(), &state) {
                (Method::Get, "/purrblish.state.json", Some(state)) => (200, state.as_str()),
                (Method::Get, "/purrblish.state.json", None) => (404, ""),
                (Method::Put | Method::Patch, "/", _) => {
                    let mut upload = format!("{method} {}", revision.trim_matches('"'));
                    upload = format!("{}:", upload.trim_end());
                    for entry in tar::Archive::new(request.as_reader()).entries().unwrap() {
                        let mut entry = entry.unwrap();
                        let path = entry.path().unwrap().to_str().unwrap().to_owned();
                        let mut contents = Vec::new();
                        entry.read_to_end(&mut contents).unwrap();
                        if path == "purrblish.delete.json" {
                            for path in serde_json::from_slice::<Vec<String>>(&contents).unwrap() {
                                upload = format!("{upload} -{path}");
                            }
                        } else {
                            upload = format!("{upload} {path}");
                            sent.insert(path, contents);
                        }
                    }
                    uploads.push(upload);
                    (204, "")
                }
                _ => (405, ""),
            };
            let etag = format!("\"r{}\"", uploads.len());
            let response = Response::from_string(body)
                .with_status_code(status)
                .with_header(Header::from_bytes("etag", etag).unwrap());
            request.respond(response).unwrap();
        }
    });

    let result = push(&Options {
        url,
        source: source.path().to_owned(),
        ..options
    });
    let (uploads, sent) = std::mem::take(&mut *seen.lock().unwrap());
    Outcome {
        result,
        uploads,
        sent,
    }
}

fn uploads(options: Options, local: Files, deployed: Option<Files>) -> Vec<String> {
    let outcome = run(options, local, deployed);
    outcome.result.unwrap();
    outcome.uploads
}

fn plain() -> Options {
    Options::default()
}

fn compressing() -> Options {
    Options {
        compress: true,
        ..Options::default()
    }
}

fn batching() -> Options {
    Options {
        max_batch: Some(1),
        ..Options::default()
    }
}

#[test]
fn later_pushes_only_send_the_difference() {
    let local = [
        ("index.html", "home v2"),
        ("keep.txt", "keep"),
        ("new/added.txt", "added"),
    ];
    let deployed = [
        ("index.html", "home"),
        ("keep.txt", "keep"),
        ("old/gone.txt", "gone"),
    ];
    let outcome = run(plain(), &local, Some(&deployed));

    // sanity check: pages get uploaded after other files, see the impl for
    // the reason
    assert_eq!(
        outcome.uploads,
        ["PATCH r0: -old/gone.txt new/added.txt index.html"]
    );

    assert_eq!(outcome.sent["index.html"], b"home v2");
    assert_eq!(
        outcome.result.unwrap(),
        Summary {
            uploaded: vec!["index.html".into(), "new/added.txt".into()],
            deleted: vec!["old/gone.txt".into()],
            ..Summary::default()
        }
    );
}

#[test]
fn nothing_is_sent_when_nothing_changed() {
    let local = [
        ("index.html", "home"),
        (HEADERS, r#"{ "*": { "x-cat": "meow" } }"#),
        (REDIRECTS, r#"[{ "source": "/old", "destination": "/" }]"#),
    ];
    let deployed = [
        ("index.html", "home"),
        (HEADERS, r#"{ "*": { "x-cat": "meow" } }"#),
        (
            REDIRECTS,
            r#"[{ "source": "/old", "destination": "/", "code": 302 }]"#,
        ),
    ];
    let outcome = run(plain(), &local, Some(&deployed));
    assert!(outcome.result.unwrap().is_noop());
    assert!(outcome.uploads.is_empty());
}

#[test]
fn rules_without_a_file_are_cleared() {
    let deployed = [
        ("index.html", "home"),
        (HEADERS, r#"{ "*": { "x-cat": "meow" } }"#),
        (
            REDIRECTS,
            r#"[{ "source": "/old", "destination": "/", "code": 302 }]"#,
        ),
    ];
    let outcome = run(plain(), &[("index.html", "home")], Some(&deployed));
    assert_eq!(
        outcome.uploads,
        [format!("PATCH r0: {HEADERS} {REDIRECTS}")]
    );
    assert_eq!(outcome.sent[HEADERS], b"{}");
    assert_eq!(outcome.sent[REDIRECTS], b"[]");
}

#[test]
fn clutter_and_ignored_files_stay_at_home() {
    let local = [
        ("index.html", "home"),
        (".DS_Store", "finder things"),
        ("blog/.DS_Store", "finder things"),
        (".well-known/security.txt", "contact"),
        (".purrignore", "*.map\n/drafts\n"),
        ("app.js.map", "new map"),
    ];
    let deployed = [
        ("index.html", "home"),
        ("app.js.map", "map"),
        ("drafts/idea.html", "idea"),
    ];
    assert_eq!(
        uploads(plain(), &local, Some(&deployed)),
        ["PATCH r0: .well-known/security.txt"]
    );
}

#[test]
fn compress_deploys_variants() {
    let page = "<p>meow meow meow</p>\n".repeat(200);
    let photo = "not really a photo ".repeat(200);
    let local = [
        ("index.html", page.as_str()),
        ("tiny.html", "too small to bother"),
        ("photo.jpg", &photo),
    ];
    let outcome = run(compressing(), &local, None);
    assert_eq!(
        outcome.uploads,
        ["PUT: photo.jpg index.html index.html.br tiny.html"]
    );

    let variant = outcome.sent["index.html.br"].as_slice();
    assert!(variant.len() < page.len());
    let mut decoded = String::new();
    brotli::Decompressor::new(variant, 4096)
        .read_to_string(&mut decoded)
        .unwrap();
    assert_eq!(decoded, page);
}

#[test]
fn compress_keeps_the_variants_of_unchanged_files() {
    let page = "<p>meow meow meow</p>\n".repeat(200);
    let deployed = [("index.html", page.as_str()), ("index.html.br", "brotli")];
    assert!(uploads(compressing(), &deployed[..1], Some(&deployed)).is_empty());
    assert_eq!(
        uploads(plain(), &deployed[..1], Some(&deployed)),
        ["PATCH r0: -index.html.br"]
    );
}

#[test]
fn compress_leaves_variants_of_the_site_alone() {
    let script = "let cat = 'meow';\n".repeat(200);
    let local = [
        ("app.js", script.as_str()),
        ("app.js.br", "the site's own brotli"),
    ];
    let outcome = run(compressing(), &local, None);
    assert_eq!(outcome.uploads, ["PUT: app.js app.js.br"]);
    assert_eq!(outcome.sent["app.js.br"], b"the site's own brotli");
}

fn blocks(blocks: usize) -> String {
    "x".repeat((blocks - 1) * 512)
}

fn half() -> String {
    blocks(1023)
}

#[test]
fn a_large_push_is_split_into_uploads() {
    let half = half();
    let local = [
        (HEADERS, r#"{ "*": { "x-cat": "meow" } }"#),
        ("a.css", &half),
        ("b.js", &half),
        ("c.png", &half),
        ("index.html", "home"),
    ];
    assert_eq!(
        uploads(batching(), &local, None),
        [
            "PUT: purrblish.headers.json a.css",
            "PATCH r1: b.js c.png",
            "PATCH r2: index.html",
        ]
    );
}

#[test]
fn redirects_and_deletions_come_in_the_last_upload() {
    let half = half();
    let local = [
        ("a.css", half.as_str()),
        ("b.js", &half),
        ("index.html", "home v2"),
        (
            REDIRECTS,
            r#"[{ "source": "/c.png", "destination": "/b.js" }]"#,
        ),
    ];
    let deployed = [
        ("a.css", "a"),
        ("b.js", "b"),
        ("c.png", "c"),
        ("index.html", "home"),
    ];
    assert_eq!(
        uploads(batching(), &local, Some(&deployed)),
        [
            "PATCH r0: a.css b.js",
            "PATCH r1: purrblish.redirects.json -c.png index.html",
        ]
    );
}

#[test]
fn batches_keep_a_file_and_its_variants_together() {
    let half = half();
    // `app.js` would fit into the first upload, but not with its variant
    let local = [
        ("a.txt", half.as_str()),
        ("app.js", &half),
        ("app.js.br", &half),
    ];
    assert_eq!(
        uploads(batching(), &local, None),
        ["PUT: a.txt", "PATCH r1: app.js app.js.br"]
    );

    // a variant that goes away does so in the upload that changes its file,
    // not with the other deletions at the end
    let local = [("app.js", half.as_str()), ("big.bin", &half)];
    let deployed = [("a.txt", "a"), ("app.js", "j"), ("app.js.br", "b")];
    assert_eq!(
        uploads(batching(), &local, Some(&deployed)),
        ["PATCH r0: -app.js.br app.js", "PATCH r1: -a.txt big.bin"]
    );
}

#[test]
fn a_file_too_large_for_a_batch_is_refused_up_front() {
    // a whole batch, which leaves no room for the end of the archive.
    let video = blocks(2048);
    for dry_run in [true, false] {
        let options = Options {
            dry_run,
            ..batching()
        };
        let local = [("index.html", "home"), ("video.mp4", &video)];
        let outcome = run(options, &local, None);
        let error = outcome.result.unwrap_err().to_string();
        assert!(error.contains("video.mp4"), "{error}");
        assert!(error.contains("the 1 MiB allowed"), "{error}");
        assert!(outcome.uploads.is_empty());
    }
}
