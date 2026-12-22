//! The account endpoints: everything under `/api/account/`.
//!
//! | Request                                                     | Answer                                         |
//! |-------------------------------------------------------------|------------------------------------------------|
//! | `POST /api/account/register` (username, password, name, jmbg, email) | `201 {"account":{...}}` and the session cookie |
//! | `POST /api/account/login` (username, password)              | `200 {"account":{...}}` and the session cookie |
//! | `POST /api/account/logout`                                  | `200 {"ok":true}`, the cookie removed          |
//! | `GET /api/account/me`                                       | `200 {"account":{...},"registrations":[...]}`  |
//! | `POST /api/account/reg` (race, shirt)                       | `201 {"registration":{...},"receipt":"..."}`   |
//!
//! These answers are different for every person, so they are built for each request and never
//! come from the prepared set. All of them carry `Cache-Control: no-store`: no browser cache and
//! no proxy may keep a copy of somebody's account.
//!
//! The session cookie `s` is `HttpOnly` (scripts cannot read it), `SameSite=Strict` (the browser
//! does not send it with requests that another site starts, which stops cross-site request
//! forgery) and `Path=/api/account` (it never travels with the page or the public state).
//!
//! Nothing here writes a log line: a log must never hold a username next to a failure reason,
//! nor a password or a JMBG.

use crate::accounts::Account;
use crate::http::{Request, Response};
use crate::model::{Race, Shirt};
use crate::router::{fail, list_json, registration_json};
use crate::sessions::SESSION_SECONDS;
use crate::store::{json_escape, App, Rejection};
use crate::{date, receipt};

/// Answers one request whose path starts with `/api/account/`.
pub fn route(req: &Request, app: &App, path: &str) -> Response {
    let resp = match (req.method.as_str(), path) {
        ("POST", "/api/account/register") => register(req, app),
        ("POST", "/api/account/login") => login(req, app),
        ("POST", "/api/account/logout") => logout(req, app),
        ("GET", "/api/account/me") => me(req, app),
        ("POST", "/api/account/reg") => reg(req, app),
        (_, "/api/account/register" | "/api/account/login" | "/api/account/logout" | "/api/account/me" | "/api/account/reg") => {
            Response::text(405, "method not allowed\n")
        }
        _ => Response::text(404, "not found\n"),
    };
    resp.with_header("Cache-Control", "no-store".to_string())
}

/// The value of the cookie named `s`, if the browser sent one. Other cookies (the `p<num>`
/// cancellation cookies never come here, but a browser may hold others) are ignored.
fn session_token(req: &Request) -> Option<&str> {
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
    let secure = if req.header("X-Forwarded-Proto") == Some("https") { "; Secure" } else { "" };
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
        Ok((account, token)) => Response::json(201, format!(r#"{{"account":{}}}"#, account_json(&account)))
            .with_header("Set-Cookie", session_cookie(req, &token, SESSION_SECONDS)),
    }
}

/// `POST /api/account/login`. A wrong password and an unknown username both answer
/// `403 bad_login`, so nobody can find out which usernames exist.
fn login(req: &Request, app: &App) -> Response {
    match app.login(&req.form_value("username"), &req.form_value("password")) {
        Err(rejection) => fail(rejection),
        Ok((account, token)) => Response::json(200, format!(r#"{{"account":{}}}"#, account_json(&account)))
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
    let regs = app.owned_by(&account);
    Response::json(
        200,
        format!(r#"{{"account":{},"registrations":{}}}"#, account_json(&account), list_json(&regs, true)),
    )
}

/// `POST /api/account/reg` with race and shirt: everything else comes from the account.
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
    match app.register_for_account(&account, race, shirt) {
        Err(rejection) => fail(rejection),
        Ok(reg) => {
            // `None`: there is no cancellation code, so the receipt prints none.
            let json = format!(
                r#"{{"registration":{},"receipt":"{}"}}"#,
                registration_json(&reg, date::now(), true),
                json_escape(&receipt::text(&reg, None))
            );
            Response::json(201, json)
        }
    }
}
