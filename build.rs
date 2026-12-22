//! Build step: joins the front-end sources in static/ into the one HTML document the server embeds.
//!
//! On the way it applies one line-based rule to every file (docs/FRONTEND.md, "What the build
//! removes"): comment lines are dropped, every remaining line is trimmed, empty lines are dropped.
//! The rule never looks inside a line, so it cannot change what a string, a regular expression,
//! a template literal or a CSS value means; it only decides which whole lines are sent.
use std::{env, fs, path::Path};

/// Which comment syntax a file uses.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Html,
    Css,
    Js,
}

fn main() {
    println!("cargo:rerun-if-changed=static");
    println!("cargo:rerun-if-changed=build.rs");
    let skeleton = fs::read_to_string("static/index.html").expect("static/index.html");
    let mut page = String::new();
    // The skeleton is walked line by line, because include lines must be recognised before the
    // comment rule: `<!--include x-->` looks like an HTML comment but is an instruction.
    // The "inside a comment" state is kept across include lines.
    let mut in_comment = false;
    for (index, line) in skeleton.lines().enumerate() {
        match include_path(line) {
            Some(path) => {
                let file = Path::new("static").join(path);
                let text = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {}", file.display(), e));
                let kind = match file.extension().and_then(|e| e.to_str()) {
                    Some("css") => Kind::Css,
                    Some("js") => Kind::Js,
                    _ => panic!("{}: only .css and .js files can be included", file.display()),
                };
                page.push_str(&strip(&text, kind, &file.display().to_string()));
            }
            None => {
                if let Some(kept) = strip_line(line, Kind::Html, "static/index.html", index + 1, &mut in_comment) {
                    page.push_str(kept);
                    page.push('\n');
                }
            }
        }
    }
    if in_comment {
        panic!("static/index.html: a comment is opened and never closed");
    }
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    fs::write(Path::new(&out).join("page.html"), page).expect("write page.html");
}

/// `<!--include css/base.css-->` -> `css/base.css`
fn include_path(line: &str) -> Option<&str> {
    line.trim().strip_prefix("<!--include ")?.strip_suffix("-->")
}

/// Applies the rule to a whole file: every kept line is trimmed and ends with exactly one newline.
/// Newlines are never joined, so JavaScript statements end exactly where they ended before.
fn strip(text: &str, kind: Kind, name: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_comment = false;
    // `str::lines` also removes a carriage return before the newline.
    for (index, line) in text.lines().enumerate() {
        if let Some(kept) = strip_line(line, kind, name, index + 1, &mut in_comment) {
            out.push_str(kept);
            out.push('\n');
        }
    }
    if in_comment {
        panic!("{}: a comment is opened and never closed", name);
    }
    out
}

/// Decides about one line: `None` drops it, `Some` keeps its trimmed text.
/// `in_comment` says whether an earlier line opened a comment that is not closed yet.
fn strip_line<'a>(line: &'a str, kind: Kind, name: &str, number: usize, in_comment: &mut bool) -> Option<&'a str> {
    let trimmed = line.trim();
    let (opener, closer) = match kind {
        Kind::Html => ("<!--", "-->"),
        Kind::Css | Kind::Js => ("/*", "*/"),
    };
    // The part of the line in which to look for the closer.
    let rest = if *in_comment {
        trimmed
    } else if kind == Kind::Js && trimmed.starts_with("//") {
        return None;
    } else if let Some(after_opener) = trimmed.strip_prefix(opener) {
        // Skipping the opener means `/*/` does not count as opened and closed at once.
        *in_comment = true;
        after_opener
    } else if trimmed.is_empty() {
        return None;
    } else {
        return Some(trimmed);
    };
    // Inside a comment: the line is dropped. If it holds the closer, the comment ends here, and
    // nothing may follow the closer, because that text would be dropped with the line.
    if let Some(at) = rest.find(closer) {
        if !rest[at + closer.len()..].trim().is_empty() {
            panic!(
                "{}:{}: text after the end of a comment would be dropped; put the comment on its own line: {}",
                name, number, trimmed
            );
        }
        *in_comment = false;
    }
    None
}
