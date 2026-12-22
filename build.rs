//! Build step: joins the front-end sources in static/ into the one HTML document the server embeds.
use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=static");
    println!("cargo:rerun-if-changed=build.rs");
    let skeleton = fs::read_to_string("static/index.html").expect("static/index.html");
    let mut page = String::new();
    for line in skeleton.lines() {
        match include_path(line) {
            Some(path) => {
                let file = Path::new("static").join(path);
                page.push_str(&fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {}", file.display(), e)));
            }
            None => {
                page.push_str(line);
                page.push('\n');
            }
        }
    }
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    fs::write(Path::new(&out).join("page.html"), page).expect("write page.html");
}

/// `<!--include css/base.css-->` -> `css/base.css`
fn include_path(line: &str) -> Option<&str> {
    line.trim().strip_prefix("<!--include ")?.strip_suffix("-->")
}
