# Security Policy

## Security Model & Boundaries

Qlink enforces cryptographic verification at the transport and identity layers so signaling and fallback relay servers remain untrusted infrastructure:

- **End-to-End Encryption (E2EE)**: Each device generates a local Ed25519 keypair to derive its permanent `QL-*` device ID. QUIC TLS 1.3 connections enforce **mutual Ed25519 public-key pinning** between Host and Viewer — neither `qlink-hub` nor Tier 3 relay nodes can decrypt media streams, input events, clipboard contents, terminal sessions, or transferred files.
- **Salted BLAKE3 Assist Codes**: One-time remote assistance codes are verified using salted BLAKE3 hashes rather than plaintext storage or transmission.
- **Ed25519 Anti-Replay**: Signaling requests and hub control actions are authenticated with Ed25519 signatures and anti-replay protection alongside per-IP/account rate limiting.
- **Zero-Telemetry Packaging**: Release artifacts are distributed via GitHub Releases with `SHA256SUMS.txt` checksums.

## Supported Versions

Security fixes are applied to the latest release on the `main` branch.

| Version | Supported |
| :--- | :--- |
| Latest release (`v2.3.x`) | Yes |
| Older releases | No |

## Reporting a Vulnerability

Do **not** report security vulnerabilities through public GitHub Issues or Discussions.

Use [GitHub Security Advisories](https://github.com/Bireo/Qlink/security/advisories/new) to submit a private report with:

- Affected component (`qlink-net`, `qlink-hub`, `qlink-host-win`, `apps/desktop`, Android, iOS, etc.) and version
- Reproduction steps or proof-of-concept
- Impact assessment (confidentiality, integrity, privilege escalation, or DoS)

We acknowledge private reports within 72 hours and coordinate fixes and disclosure timelines with the reporter.
