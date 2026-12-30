//! The few things about the server that depend on where this copy is published.

/// Language of the output without `REMOTEJECT_LANG`
pub const ENGLISH: bool = true;

/// Setup code in the data folder
pub const SETUP_FILE: &str = "setup-code.txt";

/// Output of the Windows service, in the folder with its settings
pub const SERVICE_LOG: &str = "service.log";

/// Former folder and settings file. There are none.
pub const FORMER: Option<(&str, &str)> = None;

/// Former start of the names of the settings. There is none.
pub const FORMER_PREFIX: Option<&str> = None;
