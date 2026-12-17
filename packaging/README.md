# Packaging Transmogrify

Laid out like Flamingo Files' and Flamingo Store's `packaging/`, with the same
scripts and workflow jobs.

| System | Package | Built on | Tested on |
|---|---|---|---|
| Arch Linux and derivatives | `.pkg.tar.zst` | Arch | Arch |
| Ubuntu 24.04+, Debian 13+ | `.deb` | Ubuntu 24.04 | Ubuntu 24.04, Debian 13, newest Ubuntu |
| Fedora 43+ | `.fc43.rpm` | Fedora 43 | Fedora 43, newest Fedora |
| openSUSE Tumbleweed | `.suse.rpm` | Tumbleweed | Tumbleweed |
| Anything with Flatpak | `.flatpak` | GNOME 50 runtime | builds only |
| Anything else with glibc | AppImage | Arch | Ubuntu 22.04 |

"Tested" means installed on a fresh system, started, and made to load an LV2
plugin. No sound is tested there.

## Releasing

```sh
packaging/bump-version.sh 0.2.0 "One-line summary"
git commit -am "Release 0.2.0" && git push
```

Then publish a release with the new tag `v0.2.0` on GitHub's release page, or
push the tag. Either one runs `release.yml`: it checks that every file states
the same version, builds and tests every package, and adds them to the release
with `SHA256SUMS`. The release notes are `docs/releases/<version>.md` if it
exists, otherwise the one-line summary.

To try a change without releasing, push it to a branch or run **Packages**
from the Actions tab. The packages are then on the run's page.

While the repository is private, the runs use up the account's Actions minutes,
and the Flatpak is built for x86_64 only, because GitHub's ARM runners are free
for public repositories only.

## Building one by hand

Each `build.sh` takes `deps` (installs what the build needs, as root) or an
output folder:

```sh
packaging/arch/build.sh deps && packaging/arch/build.sh out    # Arch
packaging/deb/build.sh deps && packaging/deb/build.sh out      # Debian, Ubuntu
packaging/rpm/build.sh deps && packaging/rpm/build.sh out      # Fedora, openSUSE
flatpak-builder --user --install-deps-from=flathub --force-clean build-flatpak \
    packaging/flatpak/io.github.nykouu.Transmogrify.json
packaging/ci/install-test.sh out                               # install and try it (root)
```

## Notes

- Every build links in sherpa-onnx's prebuilt static library, which its crate
  downloads. The RPM build is offline, so `make-sources.sh` gets it first. When
  the crate is updated, change `%global sherpa` in the spec too.
- `libqwen.so` (voices on the graphics card) is built once by the `qwen` job
  and put into every package. Builds by hand leave it out, unless
  `scripts/build-qwen.sh --package prebuilt` was run first.
- lilv is loaded while running (for LV2 plugins), so each package names it.
- **Flatpak:** sees plugins in your home folder and the ones installed as Linux
  Audio Flatpaks, not those in `/usr`. yabridge does not work in it, because
  Wine is outside the sandbox.
- **AppImage:** plugins run in a second copy of the program, which
  `TRANSMOGRIFY_PLUGIN_HOST` points at (see `appimage/build.sh`).
