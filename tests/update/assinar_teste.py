#!/usr/bin/env python3
"""Assinador minisign mínimo, SÓ para os testes da atualização automática.

Gera uma chave descartável e assina arquivos no formato do minisign
(Ed25519 com pré-hash BLAKE2b-512), para os testes conferirem que o Colunas
aceita uma assinatura boa e recusa as ruins. A chave dos Releases é outra e
é feita com o próprio minisign (`minisign -G`).

Uso:
  python3 -I assinar_teste.py chave <pasta>          # chave_teste.pub e .sec
  python3 -I assinar_teste.py assinar <pasta> <arquivo> <comentário-assinado> [saída]
"""
import base64
import hashlib
import os
import sys

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization


def new_key(folder):
    sk = Ed25519PrivateKey.generate()
    key_id = os.urandom(8)
    raw_sk = sk.private_bytes(serialization.Encoding.Raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
    raw_pk = sk.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    with open(os.path.join(folder, "chave_teste.sec"), "wb") as f:
        f.write(key_id + raw_sk)
    pub = base64.b64encode(b"Ed" + key_id + raw_pk).decode()
    with open(os.path.join(folder, "chave_teste.pub"), "w") as f:
        f.write(f"untrusted comment: chave de TESTE do Colunas (não é a dos Releases)\n{pub}\n")
    print(pub)


def sign(folder, path, trusted, out=None):
    with open(os.path.join(folder, "chave_teste.sec"), "rb") as f:
        data = f.read()
    key_id, sk = data[:8], Ed25519PrivateKey.from_private_bytes(data[8:40])
    with open(path, "rb") as f:
        content = f.read()
    digest = hashlib.blake2b(content, digest_size=64).digest()
    sig = sk.sign(digest)
    global_sig = sk.sign(sig + trusted.encode())
    text = (
        "untrusted comment: assinatura de teste\n"
        + base64.b64encode(b"ED" + key_id + sig).decode() + "\n"
        + "trusted comment: " + trusted + "\n"
        + base64.b64encode(global_sig).decode() + "\n"
    )
    with open(out or path + ".minisig", "w") as f:
        f.write(text)


if __name__ == "__main__":
    if sys.argv[1] == "chave":
        new_key(sys.argv[2])
    else:
        sign(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5] if len(sys.argv) > 5 else None)
