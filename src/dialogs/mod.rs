//! Dialogfenster.
pub mod about;
pub mod access;
pub mod accounts;
pub mod conn_edit;
pub mod credentials;
pub mod database;
pub mod dbsettings;
pub mod dbtool;
pub mod escrow;
pub mod folder_edit;
pub(crate) mod groups;
pub mod icon_picker;
pub mod oldstate;
pub mod options;
pub mod otp_view;
pub mod personal;
pub mod plugins;
pub mod proto_ui;
pub mod quick_connect;
pub mod rdp_exception;
pub mod rdp_personal_ui;
pub mod rekey_db;
pub mod server;
pub mod settings_groups;
pub mod snip;
pub mod superadmin;
#[cfg(windows)]
pub mod term;
#[cfg(windows)]
pub mod transfer;
pub mod toolbar;
pub mod update;
pub mod users;
#[cfg(windows)]
pub mod vnc;
pub mod who_sees;
