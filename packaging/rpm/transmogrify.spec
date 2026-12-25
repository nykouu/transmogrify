# SPDX-License-Identifier: GPL-3.0-or-later
# Fedora and openSUSE. Builds offline from the source tarball, a tarball of
# vendored crates and the prebuilt sherpa-onnx library;
# packaging/rpm/make-sources.sh gets all three.
%global sherpa 2.0.4
%ifarch aarch64
%global sherpa_arch aarch64
%else
%global sherpa_arch x64
%endif

Name:           transmogrify
Version:        0.6.0
Release:        1%{?dist}
Summary:        Speak in another voice
# Transmogrify is GPL-3.0-or-later; the vendored Rust crates and the speech
# library are MIT/Apache-2.0/BSD/ISC/Zlib/Unicode.
License:        GPL-3.0-or-later
URL:            https://github.com/nykouu/transmogrify
Source0:        %{name}-%{version}.tar.gz
Source1:        %{name}-%{version}-vendor.tar.xz
Source2:        https://github.com/k2-fsa/sherpa-onnx/releases/download/v%{sherpa}/sherpa-onnx-v%{sherpa}-linux-%{sherpa_arch}-static-lib.tar.bz2
ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo >= 1.92
BuildRequires:  rust >= 1.92
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  clang-devel
BuildRequires:  pkgconfig(gtk4) >= 4.14
BuildRequires:  pkgconfig(libadwaita-1) >= 1.5
BuildRequires:  pkgconfig(libpipewire-0.3) >= 1.0
BuildRequires:  desktop-file-utils
BuildRequires:  gettext

Requires:       hicolor-icon-theme
Requires:       pipewire
# Loaded while running, for LV2 plugins
Requires:       liblilv-0.so.0()(64bit)

# A library of its own, not for other packages
%global __provides_exclude_from ^%{_prefix}/lib/transmogrify/.*$

%description
Transmogrify listens to your microphone and publishes a virtual one that other
apps can use, with your own voice cleaned up by filters and plugins, or another
voice speaking your words. Everything runs on your own computer, unless you
choose an online voice.

%prep
%autosetup -n %{name}-%{version} -a 1
mkdir -p .cargo
cat > .cargo/config.toml <<'CFG'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
CFG

%build
export RUSTFLAGS="%{?build_rustflags}"
export SHERPA_ONNX_ARCHIVE_DIR=%{_sourcedir}
cargo build --release --locked --offline -p transmogrify

%install
./install.sh --prefix %{_prefix} --destdir %{buildroot}
# (only there if it was in the source tarball, see make-sources.sh)
echo "%{_bindir}/transmogrify" > files
[ ! -d %{buildroot}%{_prefix}/lib/transmogrify ] || echo "%{_prefix}/lib/transmogrify" >> files
%find_lang %{name}
cat %{name}.lang >> files

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.nykouu.Transmogrify.desktop
%{buildroot}%{_bindir}/transmogrify --version

%files -f files
%license COPYING
%doc README.md THIRD_PARTY_NOTICES.md
%{_datadir}/applications/io.github.nykouu.Transmogrify.desktop
%{_datadir}/metainfo/io.github.nykouu.Transmogrify.metainfo.xml
%{_datadir}/mime/packages/io.github.nykouu.Transmogrify.xml
%{_datadir}/icons/hicolor/*/apps/io.github.nykouu.Transmogrify.*

%changelog
* Sat Dec 19 2026 nykouu <nykouu@users.noreply.github.com> - 0.6.0-1
- Words to listen for, so speech recognition gets names and game terms right; DiffSinger voicebanks whose vocoder is installed separately; 31,000 more words pronounced, from Wiktionary; TI LPC voices that change your voice live; quicker switching between RVC voices and between live and other voices; RVC automatic pitch, index strength, consonant protection and volume following; pitch for cloned, built-in and online voices; better hearing of quiet and short speech

* Fri Dec 18 2026 nykouu <nykouu@users.noreply.github.com> - 0.5.0-1
- RVC voices that change your voice as you speak; singing with UTAU and DiffSinger voicebanks; online voices (ElevenLabs, Azure, Polly, Google, Uberduck, TikTok); classic voices (SharpVox, Whackintalk, TI LPC); push to talk and OSCQuery for VRChat; notifications, recent voices and monitoring in the tray

* Thu Dec 17 2026 nykouu <nykouu@users.noreply.github.com> - 0.3.0-1
- More natural voices with less delay on a graphics card (Qwen3-TTS), quick phrases, global shortcuts, and commands to control the app

* Thu Dec 17 2026 nykouu <nykouu@users.noreply.github.com> - 0.2.0-1
- New: a soundboard, background music for each voice, and None, which uses only the filters and far less memory. Passthrough no longer recognizes speech. OSC preset numbers moved up by one: 0 is None, 1 is Default Voice, 2 is the first preset

* Wed Dec 16 2026 nykouu <nykouu@users.noreply.github.com> - 0.1.0-1
- First release
