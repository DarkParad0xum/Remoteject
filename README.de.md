# Remoteject

[English](README.md)

Alle Fernverbindungen in einem Fenster: RDP, SSH, VNC, Webseiten und Dateitransfer, geordnet in einem Baum mit vererbten
Anmeldedaten. Allein mit einer Datenbankdatei oder als Team mit dem Remoteject-Server, den man selbst betreibt.

![Übersicht: links der Baum mit Favoriten und Ordnern, rechts Favoriten, zuletzt Verwendetes und was erreichbar ist](docs/screenshots/overview-de.png)

- **Verbindungen:** RDP im Tab, im eigenen Fenster oder im Vollbild, SSH im eingebauten Terminal oder mit PuTTY, VNC mit
  eingebautem Viewer (auch durch einen SSH-Tunnel), Webseiten mit Anmeldung, dazu externe Programme.
- **Dateitransfer:** SFTP, FTP und WebDAV mit zwei Spalten, Warteschlange und eingebautem Editor. Zu jeder SSH-Verbindung gehen
  auch die Dateien auf.
- **Vererbung:** Anmeldedaten und Einstellungen stehen einmal am Ordner und gelten für alles darunter.
- **Übersicht:** Favoriten, zuletzt Verwendetes, offene Sitzungen und welche Ziele gerade erreichbar sind.
- **Import** aus Remote Desktop Manager, .rdp-Dateien und Active Directory. RustDesk-Adressbücher auf Wunsch im Baum.
- **Remotehilfe:** die Computer aus dem Active Directory im Baum, mit angemeldetem Benutzer. Doppelklick bietet die
  Remoteunterstützung von Windows an.
- **SSH-Schlüssel:** erzeugen, umbenennen, als PuTTY-Datei speichern, `config` und bekannte Hosts bearbeiten.
- **Aussehen:** 8 helle und 8 dunkle Themes oder wie Windows, Schrift und Schriftgröße wählbar.
- **Sieben Sprachen:** Deutsch, Englisch, Französisch, Spanisch, Italienisch, Portugiesisch und Niederländisch.
- **Keine Grafikkarte nötig.** Das geht auch in virtuellen Maschinen und per Remotedesktop.

## Im Team

- **Remoteject-Server:** hält die Datenbank an einer Stelle, mit Docker oder unter Windows mit eigener Verwaltung. Lesen kann er die Inhalte nicht,
  entschlüsselt wird nur auf dem PC. Ist er nicht erreichbar, öffnet sich die letzte Kopie zum Lesen.
- **Rollen:** Administrator, Bearbeiter und Leser. Leser verbinden, sehen aber keine Kennwörter.
- **Geschützte Ordner:** nur ausgewählte Konten sehen sie, der Inhalt hat einen eigenen Schlüssel.
- **Persönlicher Bereich:** eigene Verbindungen, die sonst niemand sieht, auch Administratoren nicht.
- **Zweiter Faktor:** OTP oder Schlüsseldatei, Administratoren können beides verlangen.
- **Änderungsprotokoll:** wer wann was geändert hat, verkettet und signiert, ohne Kennwörter.

Was die Sperren leisten und wo sie enden, steht in [SICHERHEIT.txt](SICHERHEIT.txt).

| | |
| --- | --- |
| ![Dateitransfer mit Warteschlange](docs/screenshots/transfer-de.png) | ![Eingebautes SSH-Terminal](docs/screenshots/terminal-de.png) |
| Dateitransfer: links dieser PC, rechts der Server | SSH im eingebauten Terminal |
| ![Verbindung bearbeiten](docs/screenshots/connection-de.png) | ![Rechte an einem Ordner](docs/screenshots/access-de.png) |
| Verbindung mit geerbten Anmeldedaten oder denen einer Gruppe | Geschützter Ordner: wer ihn sieht und wer darin ändert |
| ![Änderungsprotokoll](docs/screenshots/audit-de.png) | ![SSH-Schlüssel](docs/screenshots/sshkeys-de.png) |
| Änderungsprotokoll mit Prüfung | SSH-Schlüssel mit den Hosts, die sie nutzen |
| ![Dunkles Theme](docs/screenshots/dark-de.png) | ![Benutzerverwaltung](docs/screenshots/users-de.png) |
| Dunkles Theme | Benutzerverwaltung |

Die Bilder zeigen Beispieldaten.

## Loslegen

Nötig ist Windows 10 oder 11 mit 64 Bit oder ein passender Windows Server. Die Pakete stehen unter
[Releases](https://github.com/DarkParad0xum/Remoteject/releases):

| Paket | Für |
| --- | --- |
| `Remoteject-<Version>-windows-x64-portable.zip` | in einen beliebigen Ordner entpacken und `Remoteject.exe` starten |
| `Remoteject-<Version>-windows-x64-user.msi` | nur für den eigenen Benutzer, ohne Adminrechte |
| `Remoteject-<Version>-windows-x64-system.msi` | für alle Benutzer, für die Softwareverteilung |
| `Remoteject-Server-<Version>-docker.zip` | der Server für Docker |
| `Remoteject-Server-<Version>-windows-x64-portable.zip` | der Server für Windows zum Ausprobieren |
| `Remoteject-Server-<Version>-windows-x64-user.msi` | der Server für einen Windows-Benutzer |
| `Remoteject-Server-<Version>-windows-x64-system.msi` | der Server als Windows-Dienst |

Die Pakete tragen kein Zertifikat zur Codesignatur, Windows zeigt beim ersten Start deshalb vielleicht eine Warnung. Die Prüfsummen
stehen bei jedem Release in `SHA256SUMS.txt`.

Bedienung, Konten und Datenablage beschreibt die [LIESMICH.txt](LIESMICH.txt).

## Der Server

Nötig ist er nur, wenn mehrere Personen oder PCs eine Datenbank teilen. Er läuft mit Docker oder unter Windows.

### Docker

1. `Remoteject-Server-<Version>-docker.zip` entpacken.
2. In `docker-compose.yml` bei `REMOTEJECT_HOSTNAME` den Namen eintragen, unter dem die PCs den Server erreichen. Deutsche Meldungen
   gibt es mit `REMOTEJECT_LANG: de`.
3. `docker compose up -d --build`
4. `docker logs remoteject-server` zeigt den Einrichtungscode und den Fingerabdruck des Zertifikats.

### Windows

Der Server läuft als Windows-Dienst, für einen einzelnen Benutzer oder direkt aus einem Ordner. Bei allen drei Paketen liegt die
**Remoteject-Server-Verwaltung** bei, Einstellungsdateien muss man nicht von Hand bearbeiten.

| | |
| --- | --- |
| ![Übersicht der Server-Verwaltung](docs/screenshots/server-de.png) | ![Seite Datenbanken der Server-Verwaltung](docs/screenshots/server-databases-de.png) |
| Übersicht: Zustand, Fingerabdruck und Einrichtungscode | Jede Einstellung mit Vorgabe und Erklärung |

- **Starten, stoppen, neu starten** mit einem Klick, der Zustand steht immer oben.
- **Alle Einstellungen** für Netzwerk, Zertifikat und Datenbanken. Falsche Werte meldet sie vor dem Speichern.
- **Fingerabdruck und Einrichtungscode** zum Vergleichen und Kopieren, beides braucht man beim Umziehen der Datenbank.
- **Log** auf einer eigenen Seite, Start und Fehler getrennt von Anmeldungen und Änderungen.
- **Symbol im Infobereich**, wenn gewünscht: zeigt, ob der Server läuft, und startet und stoppt ihn.

1. `Remoteject-Server-<Version>-windows-x64-system.msi` installieren, der Dienst startet von selbst.
2. Im Startmenü *Remoteject-Server-Verwaltung* öffnen und den Einrichtungscode kopieren.

### Datenbank umziehen

Die Datenbank in Remoteject öffnen und *Datei > Auf Server umziehen ...* wählen, die Adresse ist `https://<Name des Servers>:8444`. Konten, Rechte und Änderungsprotokoll kommen
mit. Alles Weitere, etwa Reverse-Proxy, Updates und Sicherung, steht in [LIESMICH-SERVER.txt](LIESMICH-SERVER.txt).

## Updates

Remoteject sieht beim Start in den Releases hier auf GitHub nach, in den Einstellungen lässt sich das abschalten. Jedes Update ist
signiert, geprüft wird die Signatur, bevor etwas ausgetauscht wird. Liegt die Datenbank auf einem Remoteject-Server, kommt die neue
Version von dort, also zuerst den Server aktualisieren. Eine Installation mit der system.msi zeigt neue Versionen nur an.

Remoteject schickt nichts nach Hause. Es verbindet sich mit den eingetragenen Zielen, dem eigenen Server und für Updates mit GitHub.

## Bauen

Nötig sind Rust (stable, `x86_64-pc-windows-msvc`) und die Visual Studio Build Tools:

    cargo build --release                       # target\release\Remoteject.exe
    cargo build --release -p remoteject-server  # der Server
    cargo test --workspace

`make-release.ps1` baut die Pakete.

## Lizenz

[MIT](LICENSE). Die Lizenzen der eingebauten Bibliotheken stehen in [assets/LICENSES.txt](assets/LICENSES.txt) und
[server/LICENSES.txt](server/LICENSES.txt). Der eingebaute VNC-Viewer ist [noVNC](https://github.com/novnc/noVNC) (MPL 2.0),
unverändert in `vendor/novnc`.
