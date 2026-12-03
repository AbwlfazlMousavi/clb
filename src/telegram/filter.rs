//! Which Telegram updates may do something. Everything that is not clearly a fresh text message or
//! button press from the one paired chat is dropped, and dropped updates get no answer at all.

use super::api::Update;

/// A message older than this is ignored (for example one sent while the Mac was asleep).
pub const MAX_AGE_SECS: u64 = 90;

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Text { text: String, message_id: i64, reply_to: Option<i64> },
    Button { id: String, data: String, message_id: i64 },
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Accept(Incoming),
    /// Why it was dropped (for the service's own log; never sent anywhere).
    Drop(&'static str),
}

pub fn classify(update: &Update, allowed_chat: i64, now: u64) -> Verdict {
    if allowed_chat == 0 {
        return Verdict::Drop("no chat is paired");
    }
    if let Some(m) = &update.message {
        let Some(from) = &m.from else { return Verdict::Drop("no sender") };
        if m.chat.kind != "private" {
            return Verdict::Drop("not a private chat");
        }
        if m.chat.id != allowed_chat || from.id != allowed_chat {
            return Verdict::Drop("not the paired chat");
        }
        if from.is_bot {
            return Verdict::Drop("sent by a bot");
        }
        if m.forward_origin.is_some() || m.forward_date.is_some() {
            return Verdict::Drop("a forwarded message");
        }
        if m.via_bot.is_some() {
            return Verdict::Drop("sent through another bot");
        }
        if now.saturating_sub(m.date) > MAX_AGE_SECS {
            return Verdict::Drop("too old");
        }
        let Some(text) = m.text.as_ref().filter(|t| !t.trim().is_empty()) else {
            return Verdict::Drop("not a text message");
        };
        return Verdict::Accept(Incoming::Text {
            text: text.clone(),
            message_id: m.message_id,
            reply_to: m.reply_to_message.as_ref().map(|r| r.message_id),
        });
    }
    if let Some(q) = &update.callback_query {
        let Some(m) = &q.message else { return Verdict::Drop("a button without its message") };
        if q.from.id != allowed_chat || m.chat.id != allowed_chat || q.from.is_bot {
            return Verdict::Drop("not the paired chat");
        }
        let Some(data) = q.data.as_ref().filter(|d| !d.is_empty() && d.len() <= 64) else {
            return Verdict::Drop("a button without data");
        };
        return Verdict::Accept(Incoming::Button { id: q.id.clone(), data: data.clone(), message_id: m.message_id });
    }
    Verdict::Drop("not a message or a button")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const ME: i64 = 42;
    const NOW: u64 = 10_000;

    fn message(patch: Value) -> Update {
        let mut m = json!({"message_id": 5, "date": NOW - 3, "chat": {"id": ME, "type": "private"},
            "from": {"id": ME, "is_bot": false}, "text": "hello"});
        for (k, v) in patch.as_object().unwrap() {
            m[k] = v.clone();
        }
        serde_json::from_value(json!({"update_id": 1, "message": m})).unwrap()
    }

    fn dropped(update: &Update) -> bool {
        matches!(classify(update, ME, NOW), Verdict::Drop(_))
    }

    #[test]
    fn my_own_fresh_text_is_accepted() {
        assert_eq!(
            classify(&message(json!({})), ME, NOW),
            Verdict::Accept(Incoming::Text { text: "hello".into(), message_id: 5, reply_to: None })
        );
        let reply = message(json!({"reply_to_message": {"message_id": 2, "date": 1, "chat": {"id": ME, "type": "private"}}}));
        assert_eq!(
            classify(&reply, ME, NOW),
            Verdict::Accept(Incoming::Text { text: "hello".into(), message_id: 5, reply_to: Some(2) })
        );
    }

    #[test]
    fn anyone_else_is_dropped() {
        assert!(dropped(&message(json!({"chat": {"id": 99, "type": "private"}, "from": {"id": 99}}))));
        // The right person, but in a group the bot was added to.
        assert!(dropped(&message(json!({"chat": {"id": -100, "type": "group"}}))));
        // A group whose id was made to look right is still not a private chat.
        assert!(dropped(&message(json!({"chat": {"id": ME, "type": "supergroup"}}))));
        // Someone else writing in my chat id cannot happen in a private chat; drop it anyway.
        assert!(dropped(&message(json!({"from": {"id": 7}}))));
        assert!(dropped(&message(json!({"from": {"id": ME, "is_bot": true}}))));
    }

    #[test]
    fn forwarded_relayed_old_and_non_text_messages_are_dropped() {
        assert!(dropped(&message(json!({"forward_origin": {"type": "user"}}))));
        assert!(dropped(&message(json!({"forward_date": 5}))));
        assert!(dropped(&message(json!({"via_bot": {"id": 1}}))));
        assert!(dropped(&message(json!({"date": NOW - MAX_AGE_SECS - 1}))));
        assert!(dropped(&message(json!({"text": null, "voice": {"file_id": "x"}}))));
        assert!(dropped(&message(json!({"text": "   "}))));
    }

    #[test]
    fn nothing_is_accepted_before_pairing() {
        assert_eq!(classify(&message(json!({})), 0, NOW), Verdict::Drop("no chat is paired"));
    }

    fn button(from: i64, chat: i64, data: Value) -> Update {
        serde_json::from_value(json!({"update_id": 2, "callback_query": {"id": "q1", "from": {"id": from, "is_bot": false},
            "message": {"message_id": 9, "date": 1, "chat": {"id": chat, "type": "private"}}, "data": data}}))
        .unwrap()
    }

    #[test]
    fn buttons_only_from_the_paired_chat() {
        assert_eq!(
            classify(&button(ME, ME, json!("s|k3f9|0|")), ME, NOW),
            Verdict::Accept(Incoming::Button { id: "q1".into(), data: "s|k3f9|0|".into(), message_id: 9 })
        );
        assert!(dropped(&button(7, ME, json!("s|k3f9|0|"))));
        assert!(dropped(&button(ME, 7, json!("s|k3f9|0|"))));
        assert!(dropped(&button(ME, ME, json!(""))));
        assert!(dropped(&button(ME, ME, json!("x".repeat(65)))));
        let no_message: Update =
            serde_json::from_value(json!({"update_id": 3, "callback_query": {"id": "q", "from": {"id": ME}, "data": "m"}})).unwrap();
        assert!(dropped(&no_message));
    }

    #[test]
    fn other_update_kinds_are_dropped() {
        let edited: Update = serde_json::from_value(json!({"update_id": 4, "edited_message": {"message_id": 1}})).unwrap();
        assert!(dropped(&edited));
    }
}
