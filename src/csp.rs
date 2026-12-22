//! The content security policy of the page (#64): a second line of defence behind `esc()`.
//!
//! The page puts server data into the document with `innerHTML`, and one function, `esc()` in
//! static/js/text.js, keeps a runner's name from becoming markup. If a name ever slipped past it,
//! this policy makes the browser refuse to run what it injected, load anything, send anything
//! anywhere, or submit a form; and no other site may show the page in a frame.
//!
//! The policy, directive by directive (why each is there and what was left out: docs/CSP.md):
//!
//! ```text
//! default-src 'none'          everything that is not named below: nothing (fonts, frames,
//!                             objects, media, workers, manifests)
//! script-src 'sha256-...'     exactly the page's one inline script, named by its hash;
//!                             no other script, no inline handler (onclick=...), no eval
//! style-src 'unsafe-inline'   the inline <style> and the style="..." attributes the page builds
//! img-src data:               the empty icon <link rel="icon" href="data:,">
//! connect-src 'self'          fetch() to this site only
//! form-action 'none'          no form is ever submitted by the browser (the page sends with fetch)
//! frame-ancestors 'none'      no site may frame the page
//! ```
//!
//! It is computed once per process from the page as the executable serves it, and sent with the
//! two full page responses (plain and gzip), never with the 304 or any other answer.

use std::sync::OnceLock;

use crate::assets::INDEX;
use crate::crypto;

/// The policy of the page this executable serves, computed on first use and kept.
pub fn page() -> &'static str {
    static POLICY: OnceLock<String> = OnceLock::new();
    POLICY.get_or_init(|| page_policy(INDEX))
}

/// The policy for the HTML document `html`: one `'sha256-<base64>'` source for every inline
/// script, in the order they occur.
///
/// An inline script is an element whose opening tag is exactly `<script>`: its text, the bytes up
/// to the next `</script>`, is hashed as it is. That is what the browser hashes (the element's
/// text, before any decoding: a script's content is raw text, entities are not decoded inside
/// it), converted to UTF-8, which the page already is. A `<script` tag with attributes is skipped:
/// the state slot `<script id="s0" type="text/plain">` is a data block, which the browser never
/// runs and never checks against the policy (HTML, "prepare the script element", returns before
/// its CSP step for a type that is not a script type), and a script with `src` would be a file,
/// of which the page has none. build.rs writes the page, so the spelling of the tag is ours.
///
/// Without any inline script the source list is `'none'`, which runs nothing.
pub fn page_policy(html: &[u8]) -> String {
    const OPEN: &[u8] = b"<script>";
    const CLOSE: &[u8] = b"</script>";
    let mut scripts = String::new();
    let mut rest = html;
    while let Some(at) = find(rest, OPEN) {
        let text = &rest[at + OPEN.len()..];
        // An opening tag without its end tag: the browser would read the script up to the end of
        // the document, and so does this.
        let end = find(text, CLOSE).unwrap_or(text.len());
        scripts.push_str(" 'sha256-");
        scripts.push_str(&crypto::base64(&crypto::sha256(&text[..end])));
        scripts.push('\'');
        rest = &text[end..];
    }
    if scripts.is_empty() {
        scripts.push_str(" 'none'");
    }
    format!(
        "default-src 'none';script-src{};style-src 'unsafe-inline';img-src data:;connect-src 'self';\
form-action 'none';frame-ancestors 'none'",
        scripts
    )
}

/// The first position of `needle` in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(text: &str) -> String {
        format!("'sha256-{}'", crypto::base64(&crypto::sha256(text.as_bytes())))
    }

    #[test]
    fn policy_hashes_the_inline_script() {
        let script = "\n{\nconst a=1;\n}\n";
        let page = format!("<!doctype html>\n<head>\n<style>\np{{}}\n</style>\n</head>\n<script>{}</script>\n", script);
        assert_eq!(
            page_policy(page.as_bytes()),
            format!(
                "default-src 'none';script-src {};style-src 'unsafe-inline';img-src data:;connect-src 'self';\
form-action 'none';frame-ancestors 'none'",
                hash(script)
            )
        );
        // Python: base64.b64encode(hashlib.sha256(b"\n{\nconst a=1;\n}\n").digest())
        assert_eq!(hash(script), "'sha256-sG3VKmf3JAom+dqv2dD55tGDI4POKO5Lt1LZ5Xgcc20='");
        // Two scripts give two hashes, in order; text after the last one does not matter.
        let two = "<script>a()</script><p>x</p><script>b()</script><p>y</p>";
        assert!(page_policy(two.as_bytes()).contains(&format!("script-src {} {};", hash("a()"), hash("b()"))));
    }

    #[test]
    fn data_blocks_and_external_scripts_are_not_hashed() {
        let page = "<script id=\"s0\" type=\"text/plain\">110\n</script><script src=\"/x.js\"></script><script>run()</script>";
        assert!(page_policy(page.as_bytes()).contains(&format!("script-src {};", hash("run()"))));
        // A page without an inline script may run nothing.
        assert!(page_policy(b"<script type=\"text/plain\">x</script>").contains("script-src 'none';"));
    }

    /// The policy of the real page: exactly one script, the one build.rs joined from static/js/,
    /// whatever the state slot holds (the slot is a data block, so the hash never changes with the
    /// state and the policy is computed once).
    #[test]
    fn the_page_has_one_hashed_script() {
        let policy = page();
        assert_eq!(policy.matches("'sha256-").count(), 1);
        let start = find(INDEX, b"<script>\n").unwrap() + 8;
        let end = start + find(&INDEX[start..], b"</script>").unwrap();
        assert!(policy.contains(&format!("'sha256-{}'", crypto::base64(&crypto::sha256(&INDEX[start..end])))));
        // Header value: no CR or LF (src/prepared.rs, `header`), plain ASCII.
        assert!(policy.bytes().all(|b| (0x20..0x7f).contains(&b)));
    }
}
