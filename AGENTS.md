# Agent Guidelines

## Development & Pull Requests

1. Enable the repository git hooks once per clone (shared across all worktrees of the clone):
   ```bash
   git config core.hooksPath .githooks
   ```
2. Before committing, ensure all local checks pass (also enforced by `.githooks/pre-commit`, using `just check` when `just` is installed):
   ```bash
   just check   # runs cargo fmt, cargo clippy, cargo test
   ```
   Do not bypass hooks with `--no-verify`.
3. **Use pull requests**: do not push changes directly to `main`. Work on a feature/chore branch, push the branch, and open a PR.
4. **Wait for CI before merging**: wait for all GitHub Actions CI checks on the PR to complete successfully before merging into `main`.

## Versioning & Releases

Whenever bumping the project version:

1. Run `just bump <version>` to update all 5 tracked version locations consistently (`Cargo.toml`, `Cargo.lock`, `packaging/arch/PKGBUILD`, `packaging/arch/aur/PKGBUILD`, and `packaging/fedora/dictate-linux.spec`):
   ```bash
   just bump <version>
   ```
   Do not commit `packaging/arch/aur/.SRCINFO` or real tarball `sha256sums` to this repository; `packaging/arch/aur/PKGBUILD` keeps `sha256sums=('SKIP')` and `.SRCINFO` is generated only at release time for the AUR.
2. Open a PR for the version bump, wait for all CI checks to pass, and merge it into `main`.
3. Once CI finishes green on `main`, the `Auto-tag release` workflow automatically creates and pushes `v<version>` (if it does not already exist) and dispatches `release.yml`.
4. `release.yml` builds all platform packages (Ubuntu `.deb`, Fedora `.rpm`, Arch `.pkg.tar.*`), publishes the GitHub Release, computes the tarball SHA-256 and `.SRCINFO` in a temp directory, and pushes directly to the AUR using `AUR_SSH_PRIVATE_KEY` (no sync PR back to this repo).
