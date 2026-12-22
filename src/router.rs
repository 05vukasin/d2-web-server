//! Routing: (method, path) -> response. This is where HTTP meets the marathon rules.
//!
//! The API speaks in codes (`"error":"full"`, `"status":"open"`); the front end turns
//! them into Serbian text for the visitor.

use crate::http::{Body, Reply, Response};
use crate::model::{Race, Registration, Shirt};
use crate::prepared::{Set, Wire};
use crate::request::{Method, Request};
use crate::store::{json_escape, valid_email, App, NewRegistration, Rejection};
use crate::{account_api, date, errors, jmbg, limit, qr, receipt};

/// Answers one request that is not a prepared answer, built for this request alone. The
/// prepared targets (`/`, `/api/state`, `/s`, `/s/<N>`) are answered before this, by
/// `http::answer_prepared`, and any other well-formed `/s/<N>` by `state_since`; a HEAD arrives
/// here as a GET (`http::answer_dynamic`).
pub fn route(req: &Request, app: &App) -> Reply {
    if cross_site(req) {
        return Reply::Fixed(errors::cross_site());
    }
    match (req.method, req.path) {
        // Everything about user accounts lives in its own module.
        (_, path) if path.starts_with("/api/account/") => account_api::route(req, app, path),
        (Method::Post, "/api/register") => register(req, app).into(),
        (Method::Post, "/api/lookup") => lookup(req, app).into(),
        (Method::Get, "/api/mine") => mine(req, app).into(),
        (Method::Post, "/api/mine/cancel") => cancel(req, app).into(),
        (Method::Get, path) if path.starts_with("/api/mine/receipt/") => receipt_file(req, app, path),
        // A wrong method answers 405 with the methods the target takes (`Allow`). `/`,
        // `/api/state` and `/s` stay in the list: a POST to them must still answer 405.
        (_, "/" | "/api/state" | "/s" | "/api/mine") => Reply::Fixed(errors::get_only()),
        (_, "/api/register" | "/api/lookup" | "/api/mine/cancel") => Reply::Fixed(errors::post_only()),
        _ => Reply::Fixed(errors::not_found()),
    }
}

/// Whether a POST comes from another site, by the browser's own word: its `Sec-Fetch-Site` is
/// present and is not `same-origin`. A page elsewhere can make a visitor's browser send a form to
/// `/api/register` or `/api/lookup` without asking first (a form body needs no preflight); it
/// cannot read the answer, but the request leaves from the visitor's address, so a busy foreign
/// page could spread guesses over thousands of addresses and the limits per address would not
/// see them. The browser writes this header itself and no script can set or change it.
///
/// What is refused: every POST marked `cross-site` or `same-site` (another host under the same
/// registrable domain is still somebody else), and `none` (a request the visitor started
/// outside any page, which for a POST never happens in normal use). What passes: `same-origin`,
/// which our own page sends, and a request without the header at all: `curl`, scripts and
/// browsers older than Chrome 76 (2019), Firefox 90 (2021) and Safari 16.4 (2023) never send it. Refusing
/// those would lock out honest clients, and letting them through costs nothing: the header only
/// guards against a browser used from another site, and a browser that knows it sends it. A
/// GET is never refused: nothing a GET does changes anything, and the cookies of `/api/mine`
/// are `SameSite=Strict` already. The refusal is a 403, so `helpers::failed_guess` charges it
/// like any wrong answer.
fn cross_site(req: &Request) -> bool {
    req.method == Method::Post && req.fetch_site.is_some_and(|site| !site.eq_ignore_ascii_case(b"same-origin"))
}

/// Whether the event loop must hand this request to a helper thread (src/helpers.rs). The loop
/// asks only about a request that `http::answer_prepared` did not answer. This function is the
/// one place where a route is classified: a new route that reaches `App` must be added here.
///
/// The rule is behaviour, not a list of favourites: a request goes to a helper when answering it
/// calls into `App`, because there it can wait. A registration writes the journal and waits for
/// its fsync while holding the state write lock; a sign-up or a log-in hashes a password for
/// about half a second; `App::mine` and `App::by_person` only read, but take the state read lock,
/// which waits while a registration holds the write lock across its fsync. On the loop, any of
/// these would stop every other client.
///
/// What stays on the loop is only chosen, never computed from the state: `/s/<N>` without a
/// prepared answer (`state_since`), and the fixed 404 and 405 answers. Keeping those here matters:
/// a scanner's flood of unknown paths must not fill the helpers' queue.
pub fn needs_helper(req: &Request) -> bool {
    // A HEAD is answered as the GET (`http::answer_dynamic`), so it is classified as one.
    let method = if req.method == Method::Head { Method::Get } else { req.method };
    match (method, req.path) {
        (
            Method::Post,
            "/api/register"
            | "/api/lookup"
            | "/api/mine/cancel"
            | "/api/account/register"
            | "/api/account/login"
            | "/api/account/logout"
            | "/api/account/reg"
            | "/api/account/reg/edit"
            | "/api/account/reg/cancel",
        ) => true,
        (Method::Get, "/api/mine" | "/api/account/me") => true,
        (Method::Get, path) => path.starts_with("/api/mine/receipt/") || path.starts_with("/api/account/receipt/"),
        // A wrong method (405) or an unknown target (404).
        _ => false,
    }
}

/// `GET /s/<N>` for an N that has no prepared answer: `prepare` publishes `/s/<V>` and the
/// versions just before it that have a list of changes shorter than the full state. Every other
/// well-formed N (too old, from the future, above `u32::MAX`, with leading zeros) gets the full
/// state, the same bytes as `GET /s`; a client then simply starts again from that version.
///
/// Well-formed is 1 to 10 ASCII digits, checked byte by byte: no `parse` on what a client sent
/// and no allocation. Anything else (`/s/`, `/s/abc`, `/s/-1`, eleven digits) is `None`, and
/// `route` answers it 404 like any unknown path.
pub fn state_since<'a>(path: &str, set: &'a Set) -> Option<&'a Wire> {
    let digits = path.strip_prefix("/s/")?.as_bytes();
    if digits.is_empty() || digits.len() > 10 || !digits.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // `/s` is in every set `prepare` builds; `None` only for a set without it (a test's).
    Some(set.find(b"/s")?.pick(None, None))
}

pub(crate) fn fail(rejection: Rejection) -> Response {
    let response = Response::json(rejection.0, format!(r#"{{"error":"{}"}}"#, rejection.1));
    if rejection.0 != 429 {
        return response;
    }
    // The server-wide limit of changes (`limit::allow_change`): when to come back, and never from
    // a cache, which would hand one visitor's 429 to everybody.
    response
        .with_header("Retry-After", limit::retry_secs(limit::CHANGES).to_string())
        .with_header("Cache-Control", "no-store".to_string())
}

/// One registration as JSON. `own` is true only when the answer goes to the device that holds
/// the registration's cookie (the 201 answer to registering and `GET /api/mine`), or to the
/// logged-in account that owns it (`/api/account/...`): only then does it carry `"ref"`, the
/// payment reference the cash desk accepts, and end with `"qr"`, the QR matrix from `qr::code`
/// that encodes it. `POST /api/lookup`, which needs only a JMBG and an e-mail, gets neither: its
/// view shows the number, race, shirt and status (static/js/lookup.js, `ticketRow`).
pub(crate) fn registration_json(r: &Registration, now: i64, own: bool) -> String {
    let mut json = format!(
        r#"{{"num":{},"name":"{}","race":"{}","shirt":"{}","vip":{},"fee":{},"#,
        r.num,
        json_escape(&r.full_name()),
        r.race.km(),
        r.shirt.as_str(),
        r.vip,
        r.pays_fee(),
    );
    if own {
        json.push_str(&format!(r#""ref":"{}","#, r.pay_ref));
    }
    json.push_str(&format!(r#""status":"{}""#, r.status(now)));
    if own {
        // Computed on every call and stored nowhere: a pure function of two stored fields.
        json.push_str(&format!(r#","qr":"{}""#, qr::code(r.num, &r.pay_ref)));
    }
    json.push('}');
    json
}

pub(crate) fn list_json(regs: &[Registration], own: bool) -> String {
    let now = date::now();
    let items: Vec<String> = regs.iter().map(|r| registration_json(r, now, own)).collect();
    format!("[{}]", items.join(","))
}

/// Cancellation tokens from cookies named `p<start number>`, e.g. `p104=<token>`.
fn tokens<'a>(req: &Request<'a>) -> Vec<(u16, &'a str)> {
    req.cookies()
        .into_iter()
        .filter_map(|(k, v)| Some((k.strip_prefix('p')?.parse().ok()?, v)))
        .collect()
}

/// The cookie is sent only to /api/mine, and JavaScript cannot read it.
fn cookie(req: &Request, num: u16, token: &str, max_age: i64) -> String {
    let secure = if req.forwarded_https { "; Secure" } else { "" };
    format!("p{}={}; HttpOnly; SameSite=Strict; Path=/api/mine; Max-Age={}{}", num, token, max_age, secure)
}

/// `POST /api/register` with form fields name, jmbg, email, race, shirt. The answer ends with
/// `"v"`, the version this registration made, so that the page puts it into its copy of the
/// state itself and asks nothing more (docs/STATE-PROTOCOL.md, "The visitor's own changes").
fn register(req: &Request, app: &App) -> Response {
    let Some(race) = Race::from_km(&req.form_value("race")) else {
        return fail(Rejection(400, "bad_race"));
    };
    let Some(shirt) = Shirt::parse(&req.form_value("shirt")) else {
        return fail(Rejection(400, "bad_shirt"));
    };
    let (name, jmbg, email) = (req.form_value("name"), req.form_value("jmbg"), req.form_value("email"));

    match app.register(NewRegistration { name: &name, jmbg: &jmbg, email: &email, race, shirt }) {
        Err(rejection) => fail(rejection),
        Ok((reg, token, version)) => {
            let now = date::now();
            let json = format!(
                r#"{{"registration":{},"code":"{}","receipt":"{}","v":{}}}"#,
                registration_json(&reg, now, true),
                token,
                json_escape(&receipt::text(&reg, Some(&token))),
                version
            );
            // The cookie lives until the day after the race.
            let max_age = (reg.race.start() + 86400 - now).max(0);
            // `no-store`: the answer carries the cancellation code, which no cache may keep.
            Response::json(201, json)
                .with_header("Set-Cookie", cookie(req, reg.num, &token, max_age))
                .with_header("Cache-Control", "no-store".to_string())
        }
    }
}

/// `GET /api/mine`: the registrations this device holds a valid cookie for.
fn mine(req: &Request, app: &App) -> Response {
    Response::json(200, list_json(&app.mine(&tokens(req)), true)).with_header("Cache-Control", "no-store".to_string())
}

/// `POST /api/lookup` with form fields jmbg, email: all registrations of one person.
/// A malformed field is named (`bad_jmbg`, `bad_email`) instead of answering an empty list,
/// so the page can tell "you mistyped" apart from "you have no registrations".
fn lookup(req: &Request, app: &App) -> Response {
    let (jmbg, email) = (req.form_value("jmbg"), req.form_value("email"));
    let (jmbg, email) = (jmbg.trim(), email.trim());
    if jmbg::birth_date(jmbg).is_none() {
        return fail(Rejection(400, "bad_jmbg"));
    }
    if !valid_email(email) {
        return fail(Rejection(400, "bad_email"));
    }
    let regs = app.by_person(jmbg, email);
    // `false`: a lookup answer never carries the payment reference, nor the QR matrix that encodes it.
    Response::json(200, list_json(&regs, false)).with_header("Cache-Control", "no-store".to_string())
}

/// `POST /api/mine/cancel` with form field num, and optionally code. `"v"` in the answer is the
/// version the cancellation made, as in `register`.
fn cancel(req: &Request, app: &App) -> Response {
    let Ok(num) = req.form_value("num").parse::<u16>() else {
        return fail(Rejection(400, "missing_num"));
    };
    // The token is typed in from the receipt (another device) or comes from the cookie (same
    // device). A typed code wins: a device may still hold a stale cookie for the same number,
    // and that must not stop the owner of the receipt from cancelling.
    let typed = req.form_value("code");
    let from_cookie = tokens(req).into_iter().find(|(n, _)| *n == num).map(|(_, t)| t);
    let token = if typed.trim().is_empty() { from_cookie } else { Some(typed.as_str()) };
    let Some(token) = token else {
        return fail(Rejection(403, "missing_code"));
    };

    match app.cancel(num, token.trim()) {
        Err(rejection) => fail(rejection),
        Ok(version) => Response::json(200, format!(r#"{{"ok":true,"v":{}}}"#, version))
            .with_header("Set-Cookie", cookie(req, num, "", 0)),
    }
}

/// `GET /api/mine/receipt/<num>`: the text receipt as a file download.
fn receipt_file(req: &Request, app: &App, path: &str) -> Reply {
    let num: Option<u16> = path.rsplit('/').next().and_then(|n| n.parse().ok());
    let owned = tokens(req);
    let Some((num, token)) = owned.iter().find(|(n, _)| Some(*n) == num) else {
        return Reply::Fixed(errors::forbidden());
    };
    match app.mine(&[(*num, token)]).first() {
        None => Reply::Fixed(errors::not_found()),
        Some(reg) => Reply::Built(Response::new(
            200,
            "text/plain; charset=utf-8",
            Body::Owned(receipt::text(reg, Some(token)).into_bytes()),
        )
        .with_header("Content-Disposition", format!("attachment; filename=\"potvrda-{}.txt\"", reg.num))
        .with_header("Cache-Control", "no-store".to_string())
        // The one kind of answer made of text a visitor typed (the name): the browser must take it
        // as the plain text it is declared to be, never guess another type (docs/CSP.md).
        .with_header("X-Content-Type-Options", "nosniff".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{self, Parsed};

    /// Every route of the API table in README.md, with its wrong methods and some unknown
    /// targets: which ones leave the loop. Only those that call into `App` do.
    #[test]
    fn prepared_routes_stay_on_the_loop() {
        let cases = [
            // Prepared, or only chosen: the loop answers them.
            ("GET", "/", false),
            ("HEAD", "/", false),
            ("GET", "/api/state", false),
            ("HEAD", "/api/state", false),
            ("GET", "/s", false),
            ("GET", "/s/7", false),
            ("GET", "/s/12345678901", false), // 404: eleven digits
            ("GET", "/qr.js", false),         // 404: no such file any more
            ("GET", "/nothing", false),
            ("GET", "/api/account/nothing", false),
            // A wrong method: 405 from a fixed answer.
            ("POST", "/", false),
            ("POST", "/api/state", false),
            ("POST", "/s", false),
            ("POST", "/api/mine", false),
            ("GET", "/api/register", false),
            ("GET", "/api/lookup", false),
            ("GET", "/api/mine/cancel", false),
            ("GET", "/api/account/register", false),
            ("GET", "/api/account/login", false),
            ("GET", "/api/account/logout", false),
            ("POST", "/api/account/me", false),
            ("GET", "/api/account/reg", false),
            ("GET", "/api/account/reg/edit", false),
            ("GET", "/api/account/reg/cancel", false),
            // They call into `App`: a helper answers them.
            ("POST", "/api/register", true),
            ("GET", "/api/mine", true),
            ("HEAD", "/api/mine", true),
            ("POST", "/api/mine/cancel", true),
            ("GET", "/api/mine/receipt/101", true),
            ("POST", "/api/lookup", true),
            ("POST", "/api/account/register", true),
            ("POST", "/api/account/login", true),
            ("POST", "/api/account/logout", true),
            ("GET", "/api/account/me", true),
            ("POST", "/api/account/reg", true),
            ("POST", "/api/account/reg/edit", true),
            ("POST", "/api/account/reg/cancel", true),
            ("GET", "/api/account/receipt/101", true),
        ];
        for (method, target, helper) in cases {
            let raw = format!("{} {} HTTP/1.1\r\nHost: x\r\n\r\n", method, target);
            let Parsed::Complete(req) = request::parse(raw.as_bytes()) else {
                panic!("{} {} does not parse", method, target);
            };
            assert_eq!(needs_helper(&req), helper, "{} {}", method, target);
        }
    }

    /// Which requests `cross_site` refuses: a POST marked by the browser as not coming from our
    /// own page. Without the header (curl, an old browser) and for a GET nothing is refused.
    #[test]
    fn only_a_post_marked_by_another_site_is_refused() {
        let cases = [
            ("POST", Some("cross-site"), true),
            ("POST", Some("same-site"), true),
            ("POST", Some("none"), true),
            ("POST", Some("same-origin"), false),
            ("POST", Some("Same-Origin"), false),
            ("POST", None, false),
            ("GET", Some("cross-site"), false),
            ("HEAD", Some("cross-site"), false),
        ];
        for (method, site, refused) in cases {
            let header = site.map_or(String::new(), |v| format!("Sec-Fetch-Site: {}\r\n", v));
            let raw = format!("{} /api/register HTTP/1.1\r\nHost: x\r\n{}\r\n", method, header);
            let Parsed::Complete(req) = request::parse(raw.as_bytes()) else {
                panic!("{} {:?} does not parse", method, site);
            };
            assert_eq!(cross_site(&req), refused, "{} {:?}", method, site);
        }
    }
}
