# Changelog

## 2.1.2 (01.01.2027)

- **New: address bar for web pages.** The address can be shown above a web page in the tab, with Back, Forward, Reload and Copy.
  You can type another address, only http and https are accepted. Turn it on with the check box "Show address bar" in the settings of
  the connection, in an open tab at any time by right-clicking the tab.
- "Reload" in the context menu of a web tab now also works if the page could not be loaded.
- **New:** with a single menu button, the word "Menu" is next to the three lines in the title bar.
- **Changed:** the green theme *Eukalyptus* replaces the light theme *Papier*. Whoever used Papier gets Eukalyptus,
  in the Server Manager as well.
- Server manual: resetting OTP in the server manager, and the data folder next to the exe.

## 2.1.1 (01.01.2027)

- **New: Remoteject Server Manager for Windows.** A program of its own changes the settings of the server, starts and stops it and
  shows the fingerprint, the setup code and the log. It comes with the system.msi, the user.msi and the portable package of the
  server and is in the Start menu. It points out wrong values before saving and asks before changes that lock out PCs.
- **Icon in the notification area** for the server, shown and hidden in the manager or hidden in the menu of the icon. It tells
  whether the server is running and starts and stops it.
- Without the service, the server on Windows now reads a `remoteject-server.conf` next to its exe as well. Environment variables
  take precedence.
- If an update of the server with the MSI fails, the previous version stays installed.
- **Server security:** the limit for rows and columns of an upload can no longer be bypassed with a planted index.
- Docker: `TZ` sets the time zone for the times in the log.
- The log warns about characters outside of ASCII in a setup code of your own, creating a database failed with them.

## 2.0.1 (30.12.2026)

- First public release.
