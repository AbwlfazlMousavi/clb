//! clb: run and control Claude Code CLI sessions from the terminal and from a private Telegram bot.
//!
//! Sessions are real, unmodified `claude` processes inside a private tmux server. Everything clb
//! knows about a session is derived from three things: the tmux pane, `meta.json` (written once at
//! launch) and `events.jsonl` (appended by observe-only hooks and by clb's own actions).

pub mod accounts;
pub mod agents;
pub mod cli;
pub mod close;
pub mod config;
pub mod control;
pub mod credit;
pub mod daemon;
pub mod dialog;
pub mod doctor;
pub mod feed;
pub mod files;
pub mod folders;
pub mod gui;
pub mod hardware;
pub mod headless;
pub mod hints;
pub mod hook;
pub mod input;
pub mod journal;
pub mod keys;
pub mod launch;
pub mod layout;
pub mod limits;
pub mod naming;
pub mod paths;
pub mod prompts;
pub mod recent;
pub mod registry;
pub mod screen;
pub mod shell;
pub mod snippets;
pub mod state;
pub mod table;
pub mod telegram;
pub mod tmux;
pub mod transfer;
pub mod tui;
pub mod usage;
pub mod util;
pub mod workspace;
