#!/usr/bin/env python3
"""Builds upstream.iterm2passwords by following SIGArchiveBuilder.m, SIGArchiveEncryption.m and
PasswordArchive.swift with Python's own crypto, so the Rust reader is checked against an
independent writer. Fixed salt and nonce keep the file reproducible. Run from this folder."""
import base64, hashlib, json, struct, unicodedata
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

PASSPHRASE = "correct horse"
ITERATIONS = 100000
SALT = bytes(range(16))
NONCE = bytes(range(0xa0, 0xac))
ENTRIES = [
    {"scope": "terminal", "accountName": "github", "userName": "george", "password": "s3cret"},
    {"scope": "browser", "accountName": "example.com", "userName": "", "password": ""},
    {"scope": "terminal", "accountName": "weird\u2002\u2014\u2002name \u2713", "userName": "\u30e6\u30fc\u30b6\u30fc", "password": "p\u00e4ssw\u00f6rd"},
]

def chunk(tag, payload):
    return struct.pack(">qq", tag, len(payload)) + payload

payload = json.dumps({"version": 1, "entries": ENTRIES}, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
key = hashlib.pbkdf2_hmac("sha256", unicodedata.normalize("NFC", PASSPHRASE).encode(), SALT, ITERATIONS, 32)
metadata = "\n".join([
    "version=2", "encryption=aes-256-gcm", "kdf=pbkdf2-sha256",
    f"kdf-iterations={ITERATIONS}", "kdf-salt=" + base64.b64encode(SALT).decode(),
]).encode()
prefix = chunk(0, b"signed-archive") + chunk(2, metadata)
header = struct.pack(">qq", 1, len(payload) + 28)
sealed = NONCE + AESGCM(key).encrypt(NONCE, payload, prefix + header)
open("upstream.iterm2passwords", "wb").write(prefix + header + sealed)
