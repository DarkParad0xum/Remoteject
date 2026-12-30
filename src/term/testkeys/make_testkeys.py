"""Wegwerf-Testschlüssel für src/term/key.rs erzeugen, ohne Fenster (PuTTYgen hat unter Windows
keine reine Befehlszeile).

    python -I src/term/testkeys/make_testkeys.py src/term/testkeys

Je Typ (ed25519, rsa 2048):
  <typ>.ppk          PuTTY-Format 3, unverschlüsselt
  <typ>-pass.ppk     PuTTY-Format 3, aes256-cbc mit Argon2id, Passphrase "test-pass-1"
  <typ>.openssh      derselbe Schlüssel im OpenSSH-Format zum Vergleich

Format wie PuTTY sshpubk.c (ppk_save_sb): MAC ist HMAC-SHA-256 über Algorithmus, Verschlüsselung,
Kommentar, öffentlichen und (aufgefüllten) privaten Teil; der Argon2-Ausgang liefert 32 Byte
AES-Schlüssel, 16 Byte IV und 32 Byte MAC-Schlüssel. Braucht das Paket cryptography (ab 44, Argon2id).
Die Schlüssel sind nur für Tests, nirgends hinterlegt.
"""

import base64
import hashlib
import hmac
import os
import struct
import sys

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ed25519, rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.kdf.argon2 import Argon2id

PASSPHRASE = b"test-pass-1"
ARGON_MEMORY, ARGON_PASSES, ARGON_PARALLEL = 8192, 3, 1


def s(b: bytes) -> bytes:
    return struct.pack(">I", len(b)) + b


def mpint(n: int) -> bytes:
    if n == 0:
        return s(b"")
    b = n.to_bytes((n.bit_length() + 8) // 8, "big")
    return s(b)


def lines(b: bytes) -> list[str]:
    t = base64.b64encode(b).decode()
    return [t[i : i + 64] for i in range(0, len(t), 64)]


def ppk(alg: str, comment: str, pub: bytes, priv: bytes, passphrase: bytes | None) -> str:
    out = [f"PuTTY-User-Key-File-3: {alg}"]
    if passphrase is None:
        enc, mac_key, kdf_lines, blob = "none", b"", [], priv
    else:
        enc = "aes256-cbc"
        salt = os.urandom(16)
        kdf = Argon2id(salt=salt, length=80, iterations=ARGON_PASSES, lanes=ARGON_PARALLEL, memory_cost=ARGON_MEMORY)
        k = kdf.derive(passphrase)
        key, iv, mac_key = k[:32], k[32:48], k[48:]
        pad = (-len(priv)) % 16
        priv = priv + os.urandom(pad)
        e = Cipher(algorithms.AES(key), modes.CBC(iv)).encryptor()
        blob = e.update(priv) + e.finalize()
        kdf_lines = [
            "Key-Derivation: Argon2id",
            f"Argon2-Memory: {ARGON_MEMORY}",
            f"Argon2-Passes: {ARGON_PASSES}",
            f"Argon2-Parallelism: {ARGON_PARALLEL}",
            f"Argon2-Salt: {salt.hex()}",
        ]
    out.append(f"Encryption: {enc}")
    out.append(f"Comment: {comment}")
    pl = lines(pub)
    out.append(f"Public-Lines: {len(pl)}")
    out += pl
    out += kdf_lines
    vl = lines(blob)
    out.append(f"Private-Lines: {len(vl)}")
    out += vl
    mac_data = s(alg.encode()) + s(enc.encode()) + s(comment.encode()) + s(pub) + s(priv)
    out.append("Private-MAC: " + hmac.new(mac_key, mac_data, hashlib.sha256).hexdigest())
    return "\r\n".join(out) + "\r\n"


def main(dest: str) -> None:
    os.makedirs(dest, exist_ok=True)
    keys = {}
    k = ed25519.Ed25519PrivateKey.generate()
    raw_pub = k.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    raw_priv = k.private_bytes(serialization.Encoding.Raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
    keys["ed25519"] = (k, "ssh-ed25519", s(b"ssh-ed25519") + s(raw_pub), s(raw_priv))
    k = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    n = k.private_numbers()
    pub = s(b"ssh-rsa") + mpint(n.public_numbers.e) + mpint(n.public_numbers.n)
    priv = mpint(n.d) + mpint(n.p) + mpint(n.q) + mpint(n.iqmp)
    keys["rsa"] = (k, "ssh-rsa", pub, priv)
    for name, (k, alg, pub, priv) in keys.items():
        comment = f"rdpm-test-{name}"
        openssh = k.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.OpenSSH, serialization.NoEncryption())
        with open(os.path.join(dest, f"{name}.openssh"), "wb") as f:
            f.write(openssh)
        with open(os.path.join(dest, f"{name}.ppk"), "w", newline="") as f:
            f.write(ppk(alg, comment, pub, priv, None))
        with open(os.path.join(dest, f"{name}-pass.ppk"), "w", newline="") as f:
            f.write(ppk(alg, comment, pub, priv, PASSPHRASE))


if __name__ == "__main__":
    main(sys.argv[1])
