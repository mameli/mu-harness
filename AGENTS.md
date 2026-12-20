## Agent skills

### Issue tracker

Issues and specs live as local markdown files under `.scratch/<feature-slug>/`. See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root). See `docs/agents/domain.md`.

### Releases

Whenever cutting a release (`vX.Y.Z`):

1. Bump `[workspace.package].version` in `Cargo.toml` and refresh `Cargo.lock` (`cargo check --workspace`, then verify `cargo check --locked --workspace`).
2. Run `cargo test`.
3. Commit, create an annotated tag `vX.Y.Z`, and push both `main` and `vX.Y.Z` to `origin`.
4. Wait for the `Release` GitHub Actions workflow on tag `vX.Y.Z` to finish publishing assets and `SHA256SUMS.txt`.
5. Update the Homebrew tap (`mameli/homebrew-mu`, local clone at `../homebrew-mu`):
   - Pull latest `main` first (`git -C ../homebrew-mu pull --ff-only`).
   - Download `SHA256SUMS.txt` via `gh release download vX.Y.Z --repo mameli/mu-harness --pattern SHA256SUMS.txt --output -`.
   - Update `version`, the four target `url`s, and their `sha256` checksums in `Formula/mu.rb`.
   - Verify syntax (`ruby -c ../homebrew-mu/Formula/mu.rb`), commit `"mu X.Y.Z"`, and push `main` in `homebrew-mu`.
