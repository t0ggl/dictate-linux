# Agent Guidelines

## Versioning & Releases

Whenever bumping the project version:

1. Update the version consistently in:
   - `Cargo.toml`
   - `Cargo.lock` (only the `dictate-linux` package entry)
   - `packaging/arch/PKGBUILD` (`pkgver`)
   - `packaging/arch/aur/PKGBUILD` (`pkgver`)
   - `packaging/arch/aur/.SRCINFO` (`pkgver` and `source` URL)
   - `packaging/fedora/dictate-linux.spec` (`Version`)
2. Always create and push the matching annotated git tag (`v<version>`) right along with the version bump commit:
   ```bash
   git tag -a v<version> -m "v<version>"
   git push origin v<version>
   ```
3. After pushing the tag, update `sha256sums` in both `packaging/arch/aur/PKGBUILD` and `packaging/arch/aur/.SRCINFO` to match the GitHub release tarball (`https://github.com/t0ggl/dictate-linux/archive/refs/tags/v<version>.tar.gz`), verify with `./packaging/arch/check-aur-sync.sh`, commit, and push.
4. Push the updated AUR package (`PKGBUILD`, `.SRCINFO`, `dictate-linux.install`) to the AUR git repository.
