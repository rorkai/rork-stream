# Crypto backend

On Apple platforms the library uses str0m's `apple-crypto` backend. It runs DTLS 1.2 and 1.3
through [dimpl](https://crates.io/crates/dimpl), and SRTP, on CryptoKit, CommonCrypto and the
Security framework. Elsewhere, such as on a Linux test runner, it uses `rust-crypto`.

The Apple backend ships no cryptographic code of its own, so the app's binary holds no
copy of BoringSSL, OpenSSL or AWS-LC to sign, declare and keep patched. It builds from source
with Xcode alone, without the C and assembly toolchain that `aws-lc-rs` and `openssl` need.
`rust-crypto` would build for iOS too. With dimpl 0.9 it also enables certificate generation
through `rcgen`, which pulls in `aws-lc-rs` (seen with `cargo tree` on 2026-12-01).

TLS to a `turns:` server is the exception. It runs on [rustls](https://github.com/rustls/rustls)
with the `ring` provider, so the binary does hold ring's cryptographic code, which builds with the
C compiler Xcode ships. The server's certificate is checked by
[rustls-platform-verifier](https://github.com/rustls/rustls-platform-verifier), which on Apple
platforms asks the Security framework, so it trusts what the device trusts.
