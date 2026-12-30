// Eigene Seite um noVNC (nur core/rfb.js, nicht dessen Oberfläche). Alles, was die Oberfläche
// betrifft (Kennwort, Fingerabdruck, Zwischenablage, Meldungen), macht Remoteject: die Seite
// meldet Ereignisse über window.ipc und bekommt Aufträge über window.rdpmVnc (src/vnc/mod.rs).
import { lastError } from './log.js';
import RFB from './novnc/core/rfb.js';

const MAX_CLIP = 1024 * 1024;
const post = (msg) => window.ipc.postMessage(JSON.stringify(msg));
// Benutzt noVNC die erweiterte Zwischenablage (immer UTF-8)? Dieselbe Bedingung wie in
// clipboardPasteFrom: Format Text und Aktion Notify. Private Felder von noVNC: fehlen sie nach einem
// Update, gilt ja, dann bleibt jeder Text, wie noVNC ihn liefert.
const extended = () => {
    const [f, a] = [rfb._clipboardServerCapabilitiesFormats, rfb._clipboardServerCapabilitiesActions];
    return !f || !a || Boolean(f[1] && a[1 << 27]);
};
// noVNC schickt ohne sie je Zeichen ein Byte: hier die Bytes von UTF-8 als Zeichen
const utf8 = (text) => Array.from(new TextEncoder().encode(text), (b) => String.fromCharCode(b)).join('');
let rfb = null;
let asked = false;

function start(o) {
    if (rfb) return;
    const url = `ws://${location.host}${location.pathname}ws`;
    rfb = new RFB(document.getElementById('screen'), url, { shared: o.shared });
    rfb.background = '#2b2b2b';
    rfb.scaleViewport = o.scale;
    rfb.resizeSession = o.resize;
    if (o.quality !== null) rfb.qualityLevel = o.quality;
    if (o.compression !== null) rfb.compressionLevel = o.compression;
    rfb.viewOnly = o.viewOnly;

    rfb.addEventListener('connect', () => {
        // Ab hier braucht sie niemand mehr
        rfb._rfbCredentials = {};
        post({ t: 'connect' });
        if (document.hasFocus()) rfb.focus();
    });
    // Manche Anmeldearten melden sich mehrfach, gefragt wird einmal
    rfb.addEventListener('credentialsrequired', (e) => {
        if (asked) return;
        asked = true;
        // Gewählte Anmeldeart (privates Feld): ohne sie fragt Remoteject wie bei Klartext
        const scheme = Number.isInteger(rfb._rfbAuthScheme) ? rfb._rfbAuthScheme : null;
        post({ t: 'credentials', types: e.detail.types, scheme });
    });
    rfb.addEventListener('serververification', (e) => {
        const key = e.detail.publickey ? btoa(String.fromCharCode(...e.detail.publickey)) : '';
        post({ t: 'verify', key });
    });
    rfb.addEventListener('securityfailure', (e) => {
        post({ t: 'security', reason: String(e.detail.reason || '').slice(0, 300) });
    });
    rfb.addEventListener('disconnect', (e) => {
        post({ t: 'disconnect', clean: e.detail.clean, why: e.detail.clean ? '' : lastError() });
    });
    // Ausgeschaltet verlässt nichts die Seite
    if (o.clipboard) rfb.addEventListener('clipboard', (e) => {
        if (e.detail.text.length <= MAX_CLIP) post({ t: 'clip', text: e.detail.text, ext: extended() });
    });
}

Object.defineProperty(window, 'rdpmVnc', {
    value: Object.freeze({
        start,
        // target nur für XVP, das sonst nach einem dritten Wert fragt
        credentials: (username, password) => { asked = false; rfb.sendCredentials({ username, password, target: '' }); },
        approve: () => rfb.approveServer(),
        viewOnly: (on) => { rfb.viewOnly = on; },
        ctrlAltDel: () => rfb.sendCtrlAltDel(),
        clip: (text, asUtf8) => rfb.clipboardPasteFrom(asUtf8 && !extended() ? utf8(text) : text),
    }),
});

// Tastatur: hat die Ansicht den Fokus, gehört er der Sitzung
const focus = () => { if (rfb) rfb.focus(); post({ t: 'focus', on: true }); };
window.addEventListener('focus', focus);
window.addEventListener('blur', () => post({ t: 'focus', on: false }));
window.addEventListener('contextmenu', (e) => e.preventDefault());
for (const ev of ['dragover', 'drop']) window.addEventListener(ev, (e) => e.preventDefault());
window.addEventListener('unhandledrejection', (e) => post({ t: 'error', why: String(e.reason).slice(0, 300) }));
window.addEventListener('error', (e) => post({ t: 'error', why: String(e.message).slice(0, 300) }));

post({ t: 'ready' });
if (document.hasFocus()) focus();
