## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Related Issue

<!-- Link related issue(s), e.g. Closes #123 -->

## Scope

- [ ] Rust core (`crates/qlink-*`)
- [ ] Desktop app (`apps/desktop`)
- [ ] Android (`mobile/android`)
- [ ] iOS (`mobile/ios`)
- [ ] Self-hosted hub / deployment (`crates/qlink-hub`, `deploy/`)
- [ ] Documentation / CI

## Verification

- [ ] `cargo test --workspace --release -- --test-threads=1`
- [ ] `npm --prefix apps/desktop run build && npm --prefix apps/desktop run test:security` (if touching `apps/desktop`)
- [ ] Verified compliance with `AGENTS.md` and `docs/RELEASE_RULES.md` (no credentials, GitHub Releases-only artifact distribution)

<!-- Paste relevant test output or local verification notes here. -->
