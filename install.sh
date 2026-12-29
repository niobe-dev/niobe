#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright (c) Viacheslav Shynkarenko

# Installs the niobe binary from a GitHub Release, and logos, Logos' binary,
# beside it from Logos' own.
#
#   curl -fsSL https://github.com/niobe-dev/niobe/releases/latest/download/install.sh | sh
#
# Settings, all optional, read from the environment:
#   NIOBE_VERSION       the release to install, e.g. v0.1.0 (default: the latest)
#   NIOBE_INSTALL_DIR   where the binaries go (default: ~/.local/bin)
#   NIOBE_DOWNLOAD_URL  where the release files are fetched from, instead of
#                       GitHub; any URL curl can read, file:// included
#   NIOBE_LOGOS         0, false, no or off installs niobe alone (default: 1)
#   LOGOS_VERSION       the Logos release to install (default: the latest)
#   LOGOS_DOWNLOAD_URL  where Logos' release files are fetched from
#
# The two LOGOS_ names are the ones Logos' own installer reads, on purpose: a
# machine set up for one installs the same release with the other.
#
# It leaves niobe-update beside niobe, which is what niobe runs to update
# itself to the newest release, so that niobe's own binary starts no program
# that reaches the network; every install writes it again.
#
# Niobe works without Logos: a logos that cannot be fetched, checked or put in
# place is said and leaves niobe installed, and a logos already on PATH
# somewhere else is left as it is rather than shadowed by a second copy.
#
# The archive is checked against the SHA-256 published beside it before
# anything is installed. The checksum comes from the same place as the archive,
# so it catches a download that arrived damaged or cut short, not one replaced
# where it is published. Nothing outside the install directory is touched:
# no shell profile is edited, no sudo is asked for.
#
# POSIX sh only, and the whole script is one function called on its last line,
# so a download cut off half way through runs nothing.

set -eu

REPO="niobe-dev/niobe"
LOGOS_REPO="niobe-dev/logos"

say() {
    printf 'niobe-install: %s\n' "$*" >&2
}

fail() {
    say "error: $*"
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || fail "needs '$1', which is not on PATH"
}

# The Rust target triple this machine runs, as the release archives are named.
target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin)
            # A shell under Rosetta reports x86_64 on Apple silicon; the
            # native binary is the one to install there.
            if [ "$arch" = "x86_64" ] &&
                [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = "1" ]; then
                arch=arm64
            fi
            os=apple-darwin
            ;;
        Linux) os=unknown-linux-musl ;;
        *) fail "no release is built for $os; build from source with cargo" ;;
    esac
    case "$arch" in
        arm64 | aarch64) arch=aarch64 ;;
        x86_64 | amd64) arch=x86_64 ;;
        *) fail "no release is built for $arch; build from source with cargo" ;;
    esac
    printf '%s-%s\n' "$arch" "$os"
}

# The download under way in this shell, if any: the process a stop ends
# before the shell does.
fetching=""

# Runs the download "$@" in the background and waits for it. A shell waiting
# for a command in the foreground takes a trapped signal only once that
# command ends, so a download that hangs would hold a stop up, or outlive the
# shell it was stopped in; waited for with `wait`, the shell takes the signal
# at once and its trap ends the download with it (stop_fetching).
fetch() {
    "$@" &
    fetching=$!
    fetched=0
    wait "$fetching" || fetched=$?
    fetching=""
    return "$fetched"
}

# Ends the download under way in this shell, if any, and waits for it to go,
# so that nothing it would say comes after the shell has gone. A background
# command ignores SIGINT, so the terminal's Ctrl+C does not reach it; SIGTERM
# does.
stop_fetching() {
    if [ -n "$fetching" ]; then
        kill -TERM "$fetching" 2>/dev/null || :
        wait "$fetching" 2>/dev/null || :
    fi
}

# Fetches the URL $1 into the file $2, or ends the install saying which tool
# could not: the URL is rarely what is wrong.
download() {
    if command -v curl >/dev/null 2>&1; then
        fetch curl --proto '=https,file' --tlsv1.2 -fsSL "$1" -o "$2" ||
            fail "curl could not download $1"
    elif command -v wget >/dev/null 2>&1; then
        wget_secure "$1" "$2" || fail "wget could not download $1"
    else
        fail "needs curl or wget to download the release"
    fi
}

# wget restricted to HTTPS. BusyBox's wget, the one Alpine ships instead of
# curl, has no --https-only and refuses the run where it is given one, so
# there the URL itself is held to https:// (or file://, as with curl) before
# it is fetched; a redirect it follows is not checked, which is what the
# option would have added.
wget_secure() {
    if wget --help 2>&1 | grep -q -- '--https-only'; then
        fetch wget -q --https-only "$1" -O "$2"
        return
    fi
    case "$1" in
        https://* | file://*) fetch wget -q "$1" -O "$2" ;;
        *) fail "this wget cannot be held to HTTPS, and $1 is not an https:// URL; install curl" ;;
    esac
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        fail "needs sha256sum or shasum to verify the download"
    fi
}

# The directory the file $1 is in, links and `..` resolved, so that two
# spellings of one directory compare equal; the path as written where it
# cannot be entered.
dir_of() {
    (CDPATH='' cd -P "$(dirname "$1")" 2>/dev/null && pwd) || dirname "$1"
}

# The release URL of the repository $1 at the version $2.
release_url() {
    case "$2" in
        latest) printf 'https://github.com/%s/releases/latest/download\n' "$1" ;;
        v*) printf 'https://github.com/%s/releases/download/%s\n' "$1" "$2" ;;
        *) printf 'https://github.com/%s/releases/download/v%s\n' "$1" "$2" ;;
    esac
}

# Installs the binary $1 from the release files at $2 into $install_dir, and
# sets $installed to what its --version printed. Every failure ends the shell
# it runs in, having installed nothing.
install_binary() {
    name=$1
    archive="$name-$triple.tar.gz"
    unpacked="$scratch/$name.d"
    mkdir "$unpacked"

    say "downloading $archive (${3})"
    download "$2/$archive" "$scratch/$archive"
    download "$2/$archive.sha256" "$scratch/$archive.sha256"

    expected=$(cut -d ' ' -f 1 <"$scratch/$archive.sha256")
    actual=$(sha256 "$scratch/$archive")
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        fail "$archive does not match its published SHA-256 (expected $expected, got $actual); nothing was installed"
    fi

    tar -xzf "$scratch/$archive" -C "$unpacked"
    # A link is followed by the test below and by the copy after it, which
    # would install whatever it leads to on this machine: no checksum covers
    # that.
    if [ -L "$unpacked/$name" ]; then
        fail "the $name in $archive is a link; nothing was installed"
    fi
    [ -f "$unpacked/$name" ] || fail "$archive holds no $name binary"

    mkdir -p "$install_dir"
    target="$install_dir/$name"
    # A directory there would take the binary inside it, and a link would be
    # replaced by it: neither leaves a binary where the message says it is.
    if [ -d "$target" ] && [ ! -L "$target" ]; then
        fail "$target is a directory; nothing was installed"
    fi
    if [ -L "$target" ]; then
        fail "$target is a link; remove it or set NIOBE_INSTALL_DIR, nothing was installed"
    fi

    # Copied beside the target and renamed over it, so a binary that is
    # running keeps its file and a failed copy leaves the old one in place.
    # Run before the rename, so a binary that does not run on this machine
    # replaces nothing.
    staging="$install_dir/.$name.new"
    # A directory there would take the copy inside it, and a link would send
    # it wherever it points; only a file of an earlier, cut-off install is
    # overwritten.
    if [ -d "$staging" ] || [ -L "$staging" ]; then
        fail "$staging is in the way; remove it, nothing was installed"
    fi
    # Named from here on, so that the cleanup on exit removes the copy
    # whichever way the install ends before the rename.
    staged=$staging
    cp "$unpacked/$name" "$staged"
    chmod 755 "$staged"
    if ! installed=$("$staged" --version 2>&1); then
        fail "the $name in $archive does not run on this machine ($installed); nothing was installed"
    fi
    mv -f "$staged" "$target" ||
        fail "could not put $name at $target; nothing was installed"
    staged=""
}

# The updater install_updater writes beside niobe, as it is written.
updater_script() {
    cat <<'UPDATER'
#!/bin/sh
# Written beside niobe by niobe's install.sh, and written again by every
# install. Niobe runs it to update itself, so that niobe's own binary starts
# no program that reaches the network:
#
#   niobe-update latest    prints the version of niobe's newest release
#   niobe-update install   installs the newest release in this directory with
#                          that release's install.sh, and logos with it where
#                          logos is in this directory too
#
# NIOBE_UPDATE_URL names where the newest release's files are read from
# instead of GitHub; any URL curl can read, file:// included.

set -eu

base=${NIOBE_UPDATE_URL:-https://github.com/niobe-dev/niobe/releases/latest/download}

say() {
    printf 'niobe-update: %s\n' "$*" >&2
}

fail() {
    say "error: $*"
    exit 1
}

# Fetches the URL $1 into the file $2, no larger than $3 bytes.
fetch() {
    curl --proto '=https,file' --tlsv1.2 --max-filesize "$3" -fsSL "$1" -o "$2" ||
        fail "could not download $1"
}

case "${1:-}" in
    latest | install) ;;
    *)
        say "usage: niobe-update latest | install"
        exit 2
        ;;
esac
command -v curl >/dev/null 2>&1 || fail "needs curl, which is not on PATH"
here=$(CDPATH='' cd -P "$(dirname "$0")" && pwd) ||
    fail "cannot find the directory it is in"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
# Ended by a signal, it still goes through the cleanup above.
trap 'exit 130' INT
trap 'exit 143' TERM

case "$1" in
    latest)
        fetch "$base/version" "$scratch/version" 1024
        version=$(head -n 1 "$scratch/version")
        # Niobe reads what this prints; a release names a plain version.
        if ! printf '%s\n' "$version" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+'; then
            fail "the newest release names no version"
        fi
        printf '%s\n' "$version"
        ;;
    install)
        fetch "$base/install.sh" "$scratch/install.sh" 1048576
        logos=0
        if [ -f "$here/logos" ]; then
            logos=1
        fi
        NIOBE_INSTALL_DIR=$here NIOBE_DOWNLOAD_URL=$base NIOBE_LOGOS=$logos \
            sh "$scratch/install.sh"
        ;;
esac
UPDATER
}

# Writes niobe-update beside niobe, copied beside its place and renamed over
# it as the binaries are. Niobe is in place by now and runs without it, so a
# place it cannot be written is said rather than undoing the install.
install_updater() {
    updater="$install_dir/niobe-update"
    staging="$install_dir/.niobe-update.new"
    for path in "$updater" "$staging"; do
        if [ -d "$path" ] || [ -L "$path" ]; then
            say "$path is in the way; niobe cannot update itself until it is removed"
            return
        fi
    done
    staged=$staging
    if ! updater_script >"$staged" || ! chmod 755 "$staged" ||
        ! mv -f "$staged" "$updater"; then
        say "could not put niobe-update at $updater; niobe cannot update itself"
        return
    fi
    staged=""
}

# Installs logos beside niobe, in a subshell of its own so that a failure ends
# that subshell and not the install: niobe is in place by now and works
# without it. The subshell runs in the background and is waited for, since a
# shell waiting for a command in the foreground runs its traps only once that
# command ends, and an async list ignores SIGINT: told to stop meanwhile, the
# install sends the subshell SIGTERM and ends at once with the status it ends
# with anywhere else. A download is waited for in the background too (fetch),
# so the subshell takes the signal at once and ends the download under way
# with it; while it runs anything else — checking the logos it fetched — it
# takes the signal once that ends, before it puts logos in place, so nothing
# is installed from it.
install_logos() {
    case "${NIOBE_LOGOS:-1}" in
        0 | false | no | off) return ;;
    esac
    existing=$(command -v logos 2>/dev/null || true)
    if [ -n "$existing" ] && [ "$(dir_of "$existing")" != "$(dir_of "$install_dir/logos")" ]; then
        say "logos is already installed at $existing; left as it is"
        return
    fi
    logos_version=${LOGOS_VERSION:-latest}
    logos_base=${LOGOS_DOWNLOAD_URL:-$(release_url "$LOGOS_REPO" "$logos_version")}

    # Set before the subshell starts, so that no signal finds the install's
    # own traps in force while it runs; one that comes before its pid is
    # known has nothing to stop yet.
    logos_pid=""
    trap '[ -z "$logos_pid" ] || kill -TERM "$logos_pid" 2>/dev/null || :; exit 130' INT
    trap '[ -z "$logos_pid" ] || kill -TERM "$logos_pid" 2>/dev/null || :; exit 143' TERM
    (
        staged=""
        trap '[ -z "$staged" ] || rm -f "$staged"' EXIT
        trap 'stop_fetching; exit 143' TERM
        install_binary logos "$logos_base" "$logos_version"
        say "installed $installed to $install_dir/logos"
    ) &
    logos_pid=$!
    status=0
    wait "$logos_pid" || status=$?
    trap 'stop_fetching; exit 130' INT
    trap 'stop_fetching; exit 143' TERM
    if [ "$status" -ne 0 ]; then
        say "logos was not installed; niobe works without it, and it can be installed later from https://github.com/$LOGOS_REPO"
    fi
}

main() {
    need uname
    need tar
    need mktemp

    version=${NIOBE_VERSION:-latest}
    install_dir=${NIOBE_INSTALL_DIR:-}
    if [ -z "$install_dir" ]; then
        [ -n "${HOME:-}" ] ||
            fail "HOME is not set; set NIOBE_INSTALL_DIR to say where niobe goes"
        install_dir="$HOME/.local/bin"
    fi
    base=${NIOBE_DOWNLOAD_URL:-$(release_url "$REPO" "$version")}

    triple=$(target)

    scratch=$(mktemp -d)
    staged=""
    trap 'rm -rf "$scratch"; [ -z "$staged" ] || rm -f "$staged"' EXIT
    # A trapped signal is only noted while a command runs, and the script then
    # goes on: told to stop, the install has to end here, or it carries on
    # and puts niobe in place. The exit runs the cleanup above, once the
    # download under way, if any, has been ended with it.
    trap 'stop_fetching; exit 130' INT
    trap 'stop_fetching; exit 143' TERM

    install_binary niobe "$base" "$version"
    say "installed $installed to $install_dir/niobe"
    install_updater

    install_logos

    case ":$PATH:" in
        *":$install_dir:"*) ;;
        *)
            say "$install_dir is not on your PATH; add it to your shell profile:"
            say "  export PATH=\"$install_dir:\$PATH\""
            ;;
    esac
    command -v claude >/dev/null 2>&1 ||
        say "niobe drives the official 'claude' CLI, which is not on PATH yet"
}

main "$@"
