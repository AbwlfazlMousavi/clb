//! The Telegram side: plain HTTPS calls to the Bot API (long polling, no webhook, nothing listens
//! on the network), a strict filter that lets only the paired chat through, and the bot's menus.

pub mod api;
pub mod bot;
pub mod filter;
pub mod format;
