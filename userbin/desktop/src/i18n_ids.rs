//! Frozen NLT string IDs for the desktop shell (#1174).
//!
//! The symbolic keys must match `locale/<lang>.toml`; `nltc` resolves them
//! through the generated `libneodos::i18n_keymap`.

pub const IDS_ICON_MY_DOCUMENTS: u32 = libneodos::i18n::key_id("desktop.icon.my_documents");
pub const IDS_ICON_STUDIO: u32 = libneodos::i18n::key_id("desktop.icon.studio");
pub const IDS_ICON_RECYCLE_BIN: u32 = libneodos::i18n::key_id("desktop.icon.recycle_bin");
pub const IDS_APP_NEOSHELL: u32 = libneodos::i18n::key_id("desktop.app.neoshell");
pub const IDS_APP_NEOTOP: u32 = libneodos::i18n::key_id("desktop.app.neotop");
pub const IDS_APP_DOOMRS: u32 = libneodos::i18n::key_id("desktop.app.doomrs");
pub const IDS_WINDOW_NEOTOP_TITLE: u32 = libneodos::i18n::key_id("desktop.window.neotop_title");
pub const IDS_TASKBAR_START: u32 = libneodos::i18n::key_id("desktop.taskbar.start");
