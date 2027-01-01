# Changelog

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
