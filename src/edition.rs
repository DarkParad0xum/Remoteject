//! The few things that depend on where this copy of the program is published.

/// API address of the repository with the releases. Public releases need no login.
pub const UPDATE_REPO: Option<&str> = Some("https://api.github.com/repos/DarkParad0xum/Remoteject");
pub const UPDATE_TOKEN: Option<&str> = Some("");

/// The files of a release are not served by the API itself.
pub const UPDATE_DOWNLOADS: Option<&str> = Some("https://github.com");

/// Name of the service in messages
pub const RELEASES_AT: &str = "GitHub";

/// Address and login are fixed and not shown in the settings.
pub const UPDATE_EDITABLE: bool = false;

/// Public half of the Ed25519 key that signs `update.json`.
pub const UPDATE_KEY: &str = "f38990e7fa64a3060f9e5a0054b8f117f6f86c4759a2f10c9b8733f725e3e9fb";

/// Start of the signed message, never change it.
pub const UPDATE_SIGN_ID: &str = "remoteject-update";

/// Folder of the crash reports in %LOCALAPPDATA%\Remoteject
pub const CRASH_FOLDER: &str = "crashes";

/// Next to the exe of the MSI for all users: updates are only shown there, never installed.
pub const MANAGED_MARKER: &str = "centrally-managed.txt";

/// Former names of folder and exe, and of the file association. There are none.
pub const FORMER: Option<(&str, &str)> = None;
pub const FORMER_PROGID: Option<&str> = None;
