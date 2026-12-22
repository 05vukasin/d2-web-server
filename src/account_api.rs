//! The account endpoints: everything under `/api/account/`.
//!
//! | Request                                                     | Answer                                         |
//! |-------------------------------------------------------------|------------------------------------------------|
//! | `POST /api/account/register` (username, password, name, jmbg, email) | `201 {"account":{...},"registrations":[...],"v":N}` and the session cookie |
//! | `POST /api/account/login` (username, password)              | `200 {"account":{...},"registrations":[...]}` and the session cookie |
//! | `POST /api/account/logout`                                  | `200 {"ok":true}`, the cookie removed          |
//! | `GET /api/account/me`                                       | `200 {"account":{...},"registrations":[...]}`  |
//! | `POST /api/account/reg` (race, shirt, package)              | `201 {"registration":{...},"receipt":"...","v":N}` |
//! | `POST /api/account/reg/edit` (num, race, shirt)             | `200 {"registration":{...},"receipt":"...","v":N}` (no `"v"` when nothing changed) |
//! | `POST /api/account/reg/cancel` (num)                        | `200 {"ok":true,"v":N}`                        |
//! | `GET /api/account/receipt/<num>`                            | the receipt as the file `potvrda-<num>.txt`    |
//!
//! `"v"` is the version the change made (`App::commit`, docs/STATE-PROTOCOL.md "The visitor's own
//! changes"), and logging in or signing up brings the account's registrations, the body of
//! `GET /api/account/me`: with both the page keeps its own copy right and asks nothing more.
//!
//! Editing, cancelling and the receipt work only on the account's own registrations
//! (`Account::owns`). A start number that belongs to somebody else answers `404 no_registration`,
//! exactly like one that does not exist, so a logged-in user cannot find out which numbers are
//! taken by whom.
//!
//! These answers are different for every person, so they are built for each request and never
//! come from the prepared set. All of them carry `Cache-Control: no-store`: no browser cache and
//! no proxy may keep a copy of somebody's account. (The bodiless 404 and 405 of `src/errors.rs`
//! do not: they say nothing about anybody.)
//!
//! The session cookie `s` is `HttpOnly` (scripts cannot read it), `SameSite=Strict` (the browser
//! does not send it with requests that another site starts, which stops cross-site request
//! forgery) and `Path=/api/account` (it never travels with the page or the public state).
//!
//! Nothing here writes a log line: a log must never hold a username next to a failure reason,
//! nor a password or a JMBG.

use crate::accounts::Account;
use crate::http::{Body, Reply, Response};
use crate::model::{Race, Registration, Shirt};
use crate::request::{Method, Request};
use crate::router::{fail, list_json, registration_json};
use crate::sessions::SESSION_SECONDS;
use crate::store::{json_escape, App, Rejection};
use crate::{date, errors, receipt};

/// Answers one request whose path starts with `/api/account/`.
pub fn route(req: &Request, app: &App, path: &str) -> Reply {
    let resp = match (req.method, path) {
        (Method::Post, "/api/account/register") => register(req, app),
        (Method::Post, "/api/account/login") => login(req, app),
        (Method::Post, "/api/account/logout") => logout(req, app),
        (Method::Get, "/api/account/me") => me(req, app),
        (Method::Post, "/api/account/reg") => reg(req, app),
        (Method::Post, "/api/account/reg/edit") => edit(req, app),
        (Method::Post, "/api/account/reg/cancel") => cancel(req, app),
        (Method::Get, p) if p.starts_with("/api/account/receipt/") => receipt_file(req, app, p),
        // A wrong method or an unknown path: one of the fixed answers of `src/errors.rs`. It
        // holds nothing about anybody, so it goes without `Cache-Control: no-store`.
        (_, "/api/account/me") => return Reply::Fixed(errors::get_only()),
        (
            _,
            "/api/account/register"
            | "/api/account/login"
            | "/api/account/logout"
            | "/api/account/reg"
            | "/api/account/reg/edit"
            | "/api/account/reg/cancel",
        ) => return Reply::Fixed(errors::post_only()),
        _ => return Reply::Fixed(errors::not_found()),
    };
    Reply::Built(resp.with_header("Cache-Control", "no-store".to_string()))
}

/// The value of the cookie named `s`, if the browser sent one. Other cookies (the `p<num>`
/// cancellation cookies never come here, but a browser may hold others) are ignored.
fn session_token<'a>(req: &Request<'a>) -> Option<&'a str> {
    req.cookies().into_iter().find(|(name, _)| *name == "s").map(|(_, value)| value)
}

/// The logged-in account, or the `401 no_session` answer to send instead. Used by every
/// endpoint that needs a login, so they all refuse in the same way.
fn logged_in(req: &Request, app: &App) -> Result<Account, Response> {
    session_token(req).and_then(|token| app.account_for(token)).ok_or_else(|| fail(Rejection(401, "no_session")))
}

/// The session cookie. `max_age` 0 tells the browser to delete it. `Secure` is added under the
/// same condition as for the `p<num>` cookies (`router::cookie`): when the proxy in front of us
/// says the visitor came over HTTPS.
fn session_cookie(req: &Request, token: &str, max_age: i64) -> String {
    let secure = if req.forwarded_https { "; Secure" } else { "" };
    format!("s={}; HttpOnly; SameSite=Strict; Path=/api/account; Max-Age={}{}", token, max_age, secure)
}

/// The public part of an account: username and full name. Never the JMBG, the e-mail or
/// anything about the password.
fn account_json(account: &Account) -> String {
    format!(
        r#"{{"username":"{}","name":"{}"}}"#,
        json_escape(&account.username),
        json_escape(&account.full_name())
    )
}

/// `{"account":{...},"registrations":[...]`, without the closing brace: the body of
/// `GET /api/account/me`, and of logging in and signing up, which therefore need no `me` after
/// them. The registrations are those the account owns, with QR (a sign-up may own some made
/// before it under the same JMBG and e-mail).
fn account_with_registrations(app: &App, account: &Account) -> String {
    let regs = app.owned_by(account);
    format!(r#"{{"account":{},"registrations":{}"#, account_json(account), list_json(&regs, true))
}

/// `POST /api/account/register`: sign-up, which also logs the new user in.
fn register(req: &Request, app: &App) -> Response {
    let created = app.create_account(
        &req.form_value("username"),
        &req.form_value("password"),
        &req.form_value("name"),
        &req.form_value("jmbg"),
        &req.form_value("email"),
    );
    match created {
        Err(rejection) => fail(rejection),
        Ok((account, token, version)) => {
            let json = format!(r#"{},"v":{}}}"#, account_with_registrations(app, &account), version);
            Response::json(201, json).with_header("Set-Cookie", session_cookie(req, &token, SESSION_SECONDS))
        }
    }
}

/// `POST /api/account/login`. A wrong password and an unknown username both answer
/// `403 bad_login`, so nobody can find out which usernames exist.
fn login(req: &Request, app: &App) -> Response {
    match app.login(&req.form_value("username"), &req.form_value("password")) {
        Err(rejection) => fail(rejection),
        Ok((account, token)) => Response::json(200, format!("{}}}", account_with_registrations(app, &account)))
            .with_header("Set-Cookie", session_cookie(req, &token, SESSION_SECONDS)),
    }
}

/// `POST /api/account/logout`: ends the session on the server (so a copied cookie stops working
/// too) and tells the browser to delete the cookie. Always `200`, with or without a session.
fn logout(req: &Request, app: &App) -> Response {
    if let Some(token) = session_token(req) {
        app.logout(token);
    }
    Response::json(200, r#"{"ok":true}"#.to_string()).with_header("Set-Cookie", session_cookie(req, "", 0))
}

/// `GET /api/account/me`: who is logged in, and every registration the account owns, with QR.
fn me(req: &Request, app: &App) -> Response {
    let account = match logged_in(req, app) {
        Ok(account) => account,
        Err(answer) => return answer,
    };
    Response::json(200, format!("{}}}", account_with_registrations(app, &account)))
}

/// The start package: `regular` (also when the field is missing) or `vip`. `None` for anything
/// else, which the caller answers with `400 bad_package`.
fn package(req: &Request) -> Option<bool> {
    match req.form_value("package").as_str() {
        "" | "regular" => Some(false),
        "vip" => Some(true),
        _ => None,
    }
}

/// The form field `num`, the start number of one of the account's registrations.
fn start_number(req: &Request) -> Result<u16, Response> {
    req.form_value("num").parse().map_err(|_| fail(Rejection(400, "missing_num")))
}

/// The answer to registering and to editing: the registration with its QR matrix, and the
/// receipt. `None`: an account registration has no cancellation code, so the receipt prints none.
/// `version`: the version the change made, sent as `"v"`; `None` (an edit that changed nothing)
/// sends none, because there is no own change for the page to apply.
fn registration_answer(status: u16, reg: &Registration, version: Option<u64>) -> Response {
    let v = version.map_or(String::new(), |v| format!(r#","v":{}"#, v));
    let json = format!(
        r#"{{"registration":{},"receipt":"{}"{}}}"#,
        registration_json(reg, date::now(), true),
        json_escape(&receipt::text(reg, None)),
        v
    );
    Response::json(status, json)
}

/// `POST /api/account/reg` with race, shirt and package: everything else comes from the account.
fn reg(req: &Request, app: &App) -> Response {
    // The session first: without it the other fields do not matter.
    let account = match logged_in(req, app) {
        Ok(account) => account,
        Err(answer) => return answer,
    };
    let Some(race) = Race::from_km(&req.form_value("race")) else {
        return fail(Rejection(400, "bad_race"));
    };
    let Some(shirt) = Shirt::parse(&req.form_value("shirt")) else {
        return fail(Rejection(400, "bad_shirt"));
    };
    let Some(vip) = package(req) else {
        return fail(Rejection(400, "bad_package"));
    };
    match app.register_for_account(&account, race, shirt, vip) {
        Err(rejection) => fail(rejection),
        Ok((reg, version)) => registration_answer(201, &reg, Some(version)),
    }
}

/// `POST /api/account/reg/edit` with num, race and shirt: the registration `num` moves to that
/// race and gets that shirt. The rules are in `App::edit`. Both race and shirt are always sent,
/// also when only one of them changes, so the request says the whole wanted result.
fn edit(req: &Request, app: &App) -> Response {
    let account = match logged_in(req, app) {
        Ok(account) => account,
        Err(answer) => return answer,
    };
    let num = match start_number(req) {
        Ok(num) => num,
        Err(answer) => return answer,
    };
    let Some(race) = Race::from_km(&req.form_value("race")) else {
        return fail(Rejection(400, "bad_race"));
    };
    let Some(shirt) = Shirt::parse(&req.form_value("shirt")) else {
        return fail(Rejection(400, "bad_shirt"));
    };
    match app.edit(&account, num, race, shirt) {
        Err(rejection) => fail(rejection),
        Ok((reg, version)) => registration_answer(200, &reg, version),
    }
}

/// `POST /api/account/reg/cancel` with num. No code is needed: the session proves who is asking,
/// and `App::cancel_for_account` checks that the registration is theirs.
fn cancel(req: &Request, app: &App) -> Response {
    let account = match logged_in(req, app) {
        Ok(account) => account,
        Err(answer) => return answer,
    };
    let num = match start_number(req) {
        Ok(num) => num,
        Err(answer) => return answer,
    };
    match app.cancel_for_account(&account, num) {
        Err(rejection) => fail(rejection),
        Ok(version) => Response::json(200, format!(r#"{{"ok":true,"v":{}}}"#, version)),
    }
}

/// `GET /api/account/receipt/<num>`: the receipt of one of the account's registrations as a file
/// download. It never holds a cancellation code: the account's registrations have none, and one
/// made earlier without an account must not show its code to whoever logs in later.
fn receipt_file(req: &Request, app: &App, path: &str) -> Response {
    let account = match logged_in(req, app) {
        Ok(account) => account,
        Err(answer) => return answer,
    };
    let num = path.rsplit('/').next().and_then(|n| n.parse::<u16>().ok());
    match num.and_then(|num| app.owned_one(&account, num)) {
        None => fail(Rejection(404, "no_registration")),
        Some(reg) => Response::new(200, "text/plain; charset=utf-8", Body::Owned(receipt::text(&reg, None).into_bytes()))
            .with_header("Content-Disposition", format!("attachment; filename=\"potvrda-{}.txt\"", reg.num))
            // Text a visitor typed: never sniffed as another type (docs/CSP.md).
            .with_header("X-Content-Type-Options", "nosniff".to_string()),
    }
}
