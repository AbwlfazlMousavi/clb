use crate::config::Telegram;
use anyhow::{anyhow, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct TgError {
    /// The HTTP status, when Telegram answered.
    pub code: Option<u16>,
    pub description: String,
    pub retry_after: Option<u64>,
}

impl std::fmt::Display for TgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(code) => write!(f, "Telegram said {code}: {}", self.description),
            None => write!(f, "cannot reach Telegram: {}", self.description),
        }
    }
}
impl std::error::Error for TgError {}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Chat {
    pub id: i64,
    #[serde(default, rename = "type")]
    pub kind: String,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Message {
    pub message_id: i64,
    #[serde(default)]
    pub date: u64,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub forward_origin: Option<Value>,
    #[serde(default)]
    pub forward_date: Option<u64>,
    #[serde(default)]
    pub via_bot: Option<Value>,
    #[serde(default)]
    pub reply_to_message: Option<Box<Message>>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

/// Leave at least this long between two messages, so Telegram does not slow the bot down.
const SPACING: Duration = Duration::from_millis(350);

#[derive(Clone)]
pub struct Api {
    agent: ureq::Agent,
    base: String,
    token: String,
    last_send: Arc<Mutex<Instant>>,
}

impl Api {
    pub fn new(tg: &Telegram) -> Result<Api> {
        let mut builder = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(20));
        let proxy = tg.proxy.trim();
        if !proxy.is_empty() {
            let bad = || anyhow!("the proxy in the config is not valid (use socks5://host:port or http://host:port)");
            // Without a scheme the library would quietly treat anything as an HTTP proxy host.
            let known = ["socks5://", "socks4://", "socks4a://", "http://"].iter().any(|scheme| proxy.starts_with(scheme));
            if !known || proxy.contains(char::is_whitespace) {
                return Err(bad());
            }
            builder = builder.proxy(ureq::Proxy::new(proxy).map_err(|_| bad())?);
        }
        let host = if tg.api_base.is_empty() { "https://api.telegram.org" } else { tg.api_base.trim_end_matches('/') };
        Ok(Api {
            agent: builder.build(),
            base: format!("{host}/bot{}", tg.token),
            token: tg.token.clone(),
            last_send: Arc::new(Mutex::new(Instant::now() - SPACING)),
        })
    }

    /// The bot token must never reach a log or a screen. Every error text passes through here.
    pub fn redact(&self, text: &str) -> String {
        if self.token.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.token, "<token>")
        }
    }

    fn call(&self, method: &str, body: &Value, timeout_secs: u64) -> Result<Value, TgError> {
        let url = format!("{}/{method}", self.base);
        let response = self.agent.post(&url).timeout(Duration::from_secs(timeout_secs)).send_json(body.clone());
        match response {
            Ok(r) => {
                let value: Value = r.into_json().map_err(|e| TgError {
                    code: None,
                    description: self.redact(&e.to_string()),
                    retry_after: None,
                })?;
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            }
            Err(ureq::Error::Status(code, r)) => {
                let value: Value = r.into_json().unwrap_or(Value::Null);
                Err(TgError {
                    code: Some(code),
                    description: self.redact(value.get("description").and_then(Value::as_str).unwrap_or("no description")),
                    retry_after: value.pointer("/parameters/retry_after").and_then(Value::as_u64),
                })
            }
            Err(e) => Err(TgError { code: None, description: self.redact(&e.to_string()), retry_after: None }),
        }
    }

    /// A call that shows something in the chat: spaced out, and tried once more when Telegram asks
    /// to wait.
    fn paced(&self, method: &str, body: &Value) -> Result<Value, TgError> {
        {
            let mut last = self.last_send.lock().unwrap_or_else(|p| p.into_inner());
            let since = last.elapsed();
            if since < SPACING {
                std::thread::sleep(SPACING - since);
            }
            *last = Instant::now();
        }
        match self.call(method, body, 30) {
            Err(e) if e.code == Some(429) && e.retry_after.map_or(false, |s| s <= 30) => {
                std::thread::sleep(Duration::from_secs(e.retry_after.unwrap_or(1) + 1));
                self.call(method, body, 30)
            }
            other => other,
        }
    }

    pub fn get_me(&self) -> Result<User, TgError> {
        let value = self.call("getMe", &json!({}), 30)?;
        serde_json::from_value(value).map_err(|e| TgError { code: None, description: e.to_string(), retry_after: None })
    }

    /// Wait up to `wait_secs` for updates after `offset`. Only messages and button presses are asked for.
    pub fn get_updates(&self, offset: i64, wait_secs: u64) -> Result<Vec<Value>, TgError> {
        let body = json!({"offset": offset, "timeout": wait_secs, "allowed_updates": ["message", "callback_query"]});
        let value = self.call("getUpdates", &body, wait_secs + 15)?;
        Ok(value.as_array().cloned().unwrap_or_default())
    }

    /// Throw away everything that queued up while nothing was listening, and return the offset to
    /// continue from. A command sent an hour ago must not be typed into a session now.
    pub fn skip_backlog(&self) -> Result<i64, TgError> {
        let last = self.get_updates(-1, 0)?;
        Ok(last.iter().filter_map(|u| u.get("update_id").and_then(Value::as_i64)).max().map_or(0, |id| id + 1))
    }

    /// Send a message; returns its id.
    pub fn send(&self, chat: i64, text: &str, html: bool, keyboard: Option<&Value>, reply_to: Option<i64>) -> Result<i64, TgError> {
        let mut body = json!({"chat_id": chat, "text": text, "link_preview_options": {"is_disabled": true}});
        if html {
            body["parse_mode"] = json!("HTML");
        }
        if let Some(k) = keyboard {
            body["reply_markup"] = k.clone();
        }
        if let Some(id) = reply_to {
            body["reply_parameters"] = json!({"message_id": id, "allow_sending_without_reply": true});
        }
        let value = self.paced("sendMessage", &body)?;
        Ok(value.get("message_id").and_then(Value::as_i64).unwrap_or(0))
    }

    /// Replace a message's text and buttons. "Nothing changed" is not an error.
    pub fn edit(&self, chat: i64, message_id: i64, text: &str, html: bool, keyboard: Option<&Value>) -> Result<(), TgError> {
        let mut body = json!({"chat_id": chat, "message_id": message_id, "text": text, "link_preview_options": {"is_disabled": true}});
        if html {
            body["parse_mode"] = json!("HTML");
        }
        if let Some(k) = keyboard {
            body["reply_markup"] = k.clone();
        }
        match self.paced("editMessageText", &body) {
            Err(e) if e.description.contains("message is not modified") => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// Send a "rich message" (Bot API 10.1 and later) written as Markdown. Unlike an ordinary
    /// message it can hold a real table. Returns its id.
    pub fn send_rich(&self, chat: i64, markdown: &str, keyboard: Option<&Value>) -> Result<i64, TgError> {
        let mut body = json!({"chat_id": chat, "rich_message": {"markdown": markdown}});
        if let Some(k) = keyboard {
            body["reply_markup"] = k.clone();
        }
        let value = self.paced("sendRichMessage", &body)?;
        Ok(value.get("message_id").and_then(Value::as_i64).unwrap_or(0))
    }

    /// The list behind Telegram's menu button, for this one chat only.
    pub fn set_commands(&self, chat: i64, commands: &[(&str, &str)]) -> Result<(), TgError> {
        let list: Vec<Value> = commands.iter().map(|(command, description)| json!({"command": command, "description": description})).collect();
        self.call("setMyCommands", &json!({"commands": list, "scope": {"type": "chat", "chat_id": chat}}), 15).map(|_| ())
    }

    pub fn answer_callback(&self, id: &str, text: &str) -> Result<(), TgError> {
        self.call("answerCallbackQuery", &json!({"callback_query_id": id, "text": text}), 15).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_never_appears_in_an_error() {
        let api = Api::new(&Telegram {
            token: "123456:SECRET-token".into(),
            chat_id: 1,
            proxy: String::new(),
            // Nothing listens here, so the call fails with an error that names the URL.
            api_base: "http://127.0.0.1:9".into(),
        })
        .unwrap();
        let error = api.get_me().unwrap_err();
        assert!(!error.to_string().contains("SECRET"), "{error}");
        assert!(!format!("{error:?}").contains("SECRET"));
        assert_eq!(api.redact("https://x/bot123456:SECRET-token/getMe"), "https://x/bot<token>/getMe");
    }

    #[test]
    fn a_bad_proxy_is_refused_with_a_clear_message() {
        let tg = Telegram { token: "t".into(), chat_id: 1, proxy: "not a proxy".into(), api_base: String::new() };
        assert!(Api::new(&tg).is_err());
    }

    #[test]
    fn updates_parse_with_only_the_fields_clb_uses() {
        let raw = json!({"update_id": 7, "message": {"message_id": 3, "date": 100, "chat": {"id": 42, "type": "private"},
            "from": {"id": 42, "is_bot": false, "first_name": "x"}, "text": "hi",
            "reply_to_message": {"message_id": 2, "date": 90, "chat": {"id": 42, "type": "private"}}}});
        let update: Update = serde_json::from_value(raw).unwrap();
        let message = update.message.unwrap();
        assert_eq!(message.text.as_deref(), Some("hi"));
        assert_eq!(message.reply_to_message.unwrap().message_id, 2);
    }
}
