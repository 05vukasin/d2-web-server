//! Build step: joins the front-end sources in static/ into the one HTML document the server embeds.
//!
//! On the way it applies one line-based rule to every file (docs/FRONTEND.md, "What the build
//! removes"): comment lines are dropped, every remaining line is trimmed, empty lines are dropped.
//! The rule never looks inside a line, so it cannot change what a string, a regular expression,
//! a template literal or a CSS value means; it only decides which whole lines are sent.
//!
//! The page has a slot for the current state (`<script id="s0" type="text/plain"></script>`,
//! docs/PAGE.md). Everything after the slot's opening tag, the TAIL, is compressed once with the
//! system `gzip` tool and kept as a raw deflate stream (`page_tail.deflate`). The server puts the
//! state in front of it as one small fixed Huffman block each time the state changes, so it never
//! compresses the whole page again. Without the `gzip` tool the tail is compressed by the same
//! small encoder the server uses for the state (src/assets/deflate.rs).
use std::{env, fs, path::Path, process::Command};

// The encoder of the server, included as a module of the build script. That file uses nothing
// from the crate, only `std`, so it compiles here as it is.
#[path = "src/assets/deflate.rs"]
mod deflate;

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
    println!("cargo:rerun-if-env-changed=PAGE_GZIP");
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
    // The page with an empty slot: what `--page` prints and what a client gets when no state is
    // embedded. src/assets.rs splits it at the same place again.
    fs::write(Path::new(&out).join("page.html"), &page).expect("write page.html");

    // The cut: HEAD ends with the slot's opening tag, TAIL starts with its `</script>`.
    let marker = format!("{}{}", SLOT_OPEN, "</script>");
    let found: Vec<usize> = page.match_indices(&marker).map(|(i, _)| i).collect();
    if found.len() != 1 {
        panic!("static/index.html: the state slot {} must occur exactly once, found {}", marker, found.len());
    }
    let at = found[0] + SLOT_OPEN.len();
    let tail_path = Path::new(&out).join("page_tail.html");
    fs::write(&tail_path, &page[at..]).expect("write page_tail.html");

    // Without gzip (or with PAGE_GZIP=off) the tail is one fixed Huffman block marked final,
    // ending on a byte boundary like gzip's own output: larger than `gzip -9`, but every build has
    // a gzip variant and the build never fails just because gzip is missing.
    let tail_deflate = compress(&tail_path, page.len() - at).unwrap_or_else(|| {
        println!("cargo:warning=gzip not found or PAGE_GZIP=off: the page tail is compressed by src/assets/deflate.rs");
        let mut bytes = Vec::new();
        deflate::fixed_block(page[at..].as_bytes(), true, &mut bytes);
        bytes
    });
    fs::write(Path::new(&out).join("page_tail.deflate"), tail_deflate).expect("write page_tail.deflate");
}

/// The opening tag of the state slot. The same text is `SLOT_OPEN` in src/assets.rs.
const SLOT_OPEN: &str = "<script id=\"s0\" type=\"text/plain\">";

/// The raw deflate stream of a file: `gzip -9 -n -c <file>` without its 10-byte header and
/// 8-byte trailer, or `None` when gzip is switched off (`PAGE_GZIP=off`), missing or failed.
///
/// The file is passed as an argument rather than piped to standard input, so nothing can block on
/// a full pipe. `-n` leaves the file name and time stamp out of the header, which keeps the build
/// reproducible and the header exactly 10 bytes. The output is accepted only if it starts with
/// the gzip magic bytes `1f 8b`, the method byte `08` (deflate) and a zero flags byte (no name,
/// comment or extra field), and if its trailer gives the length of the file (`len`).
///
/// What is left is a deflate stream whose last block is marked final. It was compressed on its
/// own, so none of its back-references reaches before its first byte: it can follow any other
/// complete blocks (docs/PAGE.md).
fn compress(file: &Path, len: usize) -> Option<Vec<u8>> {
    if env::var("PAGE_GZIP").as_deref() == Ok("off") {
        return None;
    }
    let output = Command::new("gzip").args(["-9", "-n", "-c"]).arg(file).output().ok()?;
    let bytes = output.stdout;
    let n = bytes.len();
    if !output.status.success() || n <= 18 || bytes[..4] != [0x1f, 0x8b, 0x08, 0x00] {
        return None;
    }
    if bytes[n - 4..] != (len as u32).to_le_bytes() {
        return None;
    }
    Some(bytes[10..n - 8].to_vec())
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
