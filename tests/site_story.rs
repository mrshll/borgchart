//! Keep the front page's excerpts in step with a template that brg validates.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use borgchart::config;
use borgchart::diag::Report;
use borgchart::validate::validate_with;

const PAGE: &str = "docs/index.html";
const FIXTURE: &str = "tests/fixtures/site-story";

fn repo_path(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error}; check the story and its fixture",
            path.display()
        )
    })
}

fn fixture_files() -> BTreeSet<String> {
    fs::read_dir(repo_path(FIXTURE).join("example-dev-team"))
        .expect("restore the site story's example-dev-team template fixture")
        .map(|entry| {
            let entry = entry.expect("read the example-dev-team template fixture");
            format!("example-dev-team/{}", entry.file_name().to_string_lossy())
        })
        .collect()
}

fn excerpts(page: &str) -> impl Iterator<Item = (&str, &str)> {
    page.split("<pre ").skip(1).filter_map(|block| {
        let (attributes, rest) = block.split_once('>')?;
        let (_, file) = attributes.split_once("data-file=\"")?;
        let (file, _) = file.split_once('"').expect("close the data-file attribute");
        let (excerpt, _) = rest
            .split_once("</pre>")
            .expect("close the story's excerpt with </pre>");
        Some((file, excerpt))
    })
}

fn excerpt_text(mut html: &str) -> String {
    let mut text = String::new();
    while let Some((before, tag)) = html.split_once('<') {
        text.push_str(before);
        let (tag, after) = tag.split_once('>').expect("close the excerpt's HTML tag");
        html = if tag == r#"span class="note""# {
            after
                .split_once("</span>")
                .expect("close the excerpt's annotation with </span>")
                .1
        } else {
            after
        };
    }
    text.push_str(html);
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[test]
fn story_template_has_only_the_documented_slack_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = dir.path().canonicalize().unwrap().join("templates");
    let team = catalog.join("example-dev-team");
    fs::create_dir_all(&team).unwrap();
    for file in fixture_files() {
        fs::copy(repo_path(FIXTURE).join(&file), catalog.join(&file)).unwrap();
    }
    let config_file = dir.path().join("config.yaml");
    fs::write(
        &config_file,
        format!("schema: 1\ntemplates: [{}]\n", catalog.display()),
    )
    .unwrap();

    let mut report = Report::default();
    let config = config::load_file(&config_file, &mut report).expect("the test's config loads");
    let (validation, validated) = validate_with(&team, config);
    report.diags.extend(validation.diags);
    let expected = BTreeSet::from([
        "role `lead`: receives work from a plugin process but is unrestricted. Text it reads can steer it, and it can message any unrestricted member of its tree",
        "role `lead`: is granted `slack`, which runs a background process, but is unrestricted",
    ]);
    let warnings: BTreeSet<_> = report
        .warnings()
        .map(|diag| diag.message.as_str())
        .collect();
    assert!(
        validated.is_some() && report.diags.len() == expected.len() && warnings == expected,
        "{FIXTURE}/example-dev-team: fix the template or update the story's Slack warning:\n{}",
        report
            .diags
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn story_excerpt_lines_match_the_fixture_in_order() {
    let page = read(&repo_path(PAGE));
    let files = fixture_files();
    for (file, html) in excerpts(&page).filter(|(file, _)| files.contains(*file)) {
        let source = read(&repo_path(FIXTURE).join(file));
        let excerpt = excerpt_text(html);
        let shown = excerpt.lines().map(str::trim_end);
        let mut remaining = source.lines().map(str::trim_end);
        if file.ends_with(".md") {
            assert_eq!(
                shown.collect::<Vec<_>>(),
                remaining.collect::<Vec<_>>(),
                "{PAGE}: show the complete role file from {FIXTURE}/{file}"
            );
            continue;
        }
        for line in shown {
            if line.trim() == "…" {
                continue;
            }
            assert!(
                remaining.any(|candidate| candidate == line),
                "{PAGE}: excerpt line {line:?} is missing or out of order in {FIXTURE}/{file}; update the excerpt or its fixture"
            );
        }
    }
}

#[test]
fn story_excerpts_cover_the_fixture_files() {
    let page = read(&repo_path(PAGE));
    let files = fixture_files();
    let mut shown = BTreeSet::new();
    let mut blocks = 0;
    for (file, _) in excerpts(&page) {
        assert!(
            files.contains(file) && repo_path(FIXTURE).join(file).is_file(),
            "{PAGE}: data-file={file:?} has no fixture file; point it at a file in {FIXTURE}/example-dev-team"
        );
        shown.insert(file.to_owned());
        blocks += 1;
    }
    assert_eq!(
        blocks,
        page.matches("data-file=").count(),
        "{PAGE}: put each data-file attribute on its own <pre> excerpt"
    );
    if let Some(file) = files.difference(&shown).next() {
        panic!("{PAGE}: add a data-file excerpt for {FIXTURE}/{file}");
    }
}
