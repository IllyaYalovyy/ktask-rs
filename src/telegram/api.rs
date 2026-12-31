//! Only this client sees the token. In particular, HTTP errors can contain the request URL.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::time::Duration;
use ureq::Agent;

pub(super) struct Bot {
    client: Agent,
    url: String,
    pub name: String,
    pub id: i64,
    pub retry_after: u64,
}

impl Bot {
    pub fn connect(token: &str, port: Option<u16>) -> Result<Self> {
        let valid = token.split_once(':').is_some_and(|(id, secret)| {
            id.parse::<u64>().is_ok()
                && !secret.is_empty()
                && secret
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        });
        ensure!(valid, "Pass the Telegram bot token on standard input.");
        let base = port.map_or_else(
            || "https://api.telegram.org".into(),
            |port| format!("http://127.0.0.1:{port}"),
        );
        let config = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(12)))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build();
        let mut bot = Bot {
            client: config.into(),
            url: format!("{base}/bot{token}"),
            name: String::new(),
            id: 0,
            retry_after: 0,
        };
        let me = bot.call("getMe", json!({}))?;
        bot.name = me["username"]
            .as_str()
            .context("Telegram gave no bot username.")?
            .to_owned();
        bot.id = me["id"].as_i64().context("Telegram gave no bot ID.")?;
        Ok(bot)
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value> {
        let mut response = self
            .client
            .post(format!("{}/{method}", self.url))
            .content_type("application/json")
            .send(args.to_string())
            .map_err(|_| anyhow::anyhow!("Could not reach Telegram for {method}."))?;
        let text = response
            .body_mut()
            .read_to_string()
            .ok()
            .context("Could not read Telegram's answer.")?;
        let mut body: Value =
            serde_json::from_str(&text).context("Unexpected answer from Telegram.")?;
        if body["ok"] != true {
            self.retry_after = body["parameters"]["retry_after"].as_u64().unwrap_or(0);
            let code = body["error_code"].as_i64().unwrap_or(0);
            let reason = match code {
                401 => "Check the bot token.",
                409 => "Check for another listener or a webhook using this bot.",
                400 | 403 => "Check the chat ID and the bot's permissions.",
                429 => "Telegram asked us to slow down.",
                _ => "Try again later.",
            };
            bail!("Telegram refused {method} ({code}). {reason}");
        }
        Ok(body["result"].take())
    }

    pub fn updates(&mut self, offset: i64, identify: bool) -> Result<Vec<Value>> {
        let kinds = if identify {
            json!(["message", "channel_post"])
        } else {
            json!(["message"])
        };
        let updates = self.call(
            "getUpdates",
            json!({
                "offset": offset, "limit": 20, "timeout": 4, "allowed_updates": kinds
            }),
        )?;
        Ok(serde_json::from_value(updates)?)
    }

    pub fn send(&mut self, chat: i64, text: &str, reply: Option<i64>) -> Result<()> {
        let mut args = json!({"chat_id":chat, "text":short(text, 4000),
            "link_preview_options":{"is_disabled":true}});
        if let Some(id) = reply {
            args["reply_parameters"] = json!({"message_id":id, "allow_sending_without_reply":true});
        }
        self.call("sendMessage", args)?;
        Ok(())
    }
}

pub(super) fn short(text: &str, limit: usize) -> String {
    let mut left = limit;
    for (at, c) in text.char_indices() {
        if left <= c.len_utf16() {
            return format!("{}…", &text[..at]);
        }
        left -= c.len_utf16();
    }
    text.to_owned()
}
