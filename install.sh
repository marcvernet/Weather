#!/usr/bin/env bash
#
# Weather — build and install the Flatpak, then make it available in GNOME.
#
#   ./install.sh              build + install + verify (does not launch)
#   ./install.sh --launch     ... and start it afterwards
#   ./install.sh --uninstall  remove the installed app
#   ./install.sh --purge      ... and drop build dirs, ./vendor, repo and config
#
# Requirements: flatpak (and network access on first run, to pull the GNOME
# runtime/SDK and flatpak-builder from Flathub, and again whenever Cargo.lock
# changes, so flatpak-builder can fetch the checksummed crates listed in the
# manifest). The sandboxed cargo build itself runs --offline.

set -euo pipefail

APP_ID="com.github.marcvernet.Weather"
MANIFEST="build-aux/flatpak/${APP_ID}.json"
RUNTIME="org.gnome.Platform//50"
SDK="org.gnome.Sdk//50"
# GNOME 50's SDK pulls extensions from the 25.08 branch (see its
# required-extensions metadata), so that is the branch we install.
SDK_EXT="org.freedesktop.Sdk.Extension.rust-stable//25.08"
BUILDER_APP="org.flatpak.Builder"
FLATHUB_URL="https://dl.flathub.org/repo/flathub.flatpakrepo"
REPO_DIR="${HOME}/.weather-repo"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

# ---------------------------------------------------------------- output ----
if [ -t 1 ]; then
  B=$'\033[1m'; G=$'\033[32m'; Y=$'\033[33m'; R=$'\033[31m'; N=$'\033[0m'
else
  B=""; G=""; Y=""; R=""; N=""
fi
step() { printf '%s==>%s %s\n' "$B" "$N" "$*"; }
ok()   { printf '    %s✓%s %s\n' "$G" "$N" "$*"; }
warn() { printf '    %s!%s %s\n' "$Y" "$N" "$*"; }
die()  { printf '%serror:%s %s\n' "$R" "$N" "$*" >&2; exit 1; }

usage() {
  sed -n '3,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

# ------------------------------------------------------------- uninstall ----
do_uninstall() {
  local purge=0
  [ "${1:-}" = "--purge" ] && purge=1
  step "Removing ${APP_ID}"
  if flatpak list --app --columns=application | grep -qx "$APP_ID"; then
    flatpak uninstall --user -y "$APP_ID"
    ok "uninstalled"
  else
    warn "not installed"
  fi
  if [ "$purge" = 1 ]; then
    step "Purging build artefacts, local repo and configuration"
    rm -rf builddir .flatpak-builder .vendor-scratch vendor "$REPO_DIR"
    rm -f .cargo/vendor-stamp
    rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/$APP_ID"
    ok "removed builddir/, .flatpak-builder/, vendor/, ${REPO_DIR} and the app config"
  fi
  ok "done"
}

# ------------------------------------------------------------ prerequisite ----
# Accepts a ref like "org.gnome.Sdk//50": ask flatpak itself rather than
# pattern-matching ref strings (arch/branch live in the ref).
have_ref() { flatpak info --show-ref "$1" >/dev/null 2>&1; }
# For extensions: any branch will do, it must simply be the one the SDK wants.
have_any() { flatpak list --runtime --columns=ref | grep -q "^$1/"; }

ensure_flathub() {
  if flatpak remotes --columns=name 2>/dev/null | grep -qx flathub; then
    ok "flathub remote configured"
    return
  fi
  step "Adding the flathub remote"
  flatpak remote-add --if-not-exists --user flathub "$FLATHUB_URL"
  ok "flathub added"
}

ensure_runtime() {
  local ref="$1" friendly="$2"
  if have_ref "$ref"; then
    ok "${friendly} present"
    return
  fi
  step "Installing ${friendly} from flathub (one-off download)"
  flatpak install -y --user "flathub/${ref}"
  have_ref "$ref" || die "${friendly} still missing after install"
  ok "${friendly} installed"
}

ensure_extension() {
  local name="$1" branch="$2"
  if have_any "$name"; then
    local got
    got="$(flatpak list --runtime --columns=ref | grep "^$name/" | head -1)"
    ok "${name##*.} extension present (${got##*/})"
    return
  fi
  step "Installing the ${name##*.} extension from flathub"
  flatpak install -y --user "flathub/${name}//${branch}"
  have_any "$name" || die "${name} still missing after install"
  ok "${name##*.} extension installed"
}

pick_builder() {
  if command -v flatpak-builder >/dev/null 2>&1; then
    BUILDER=(flatpak-builder)
    ok "using system flatpak-builder"
    return
  fi
  if ! have_ref "$BUILDER_APP"; then
    step "Installing ${BUILDER_APP} from flathub (one-off download)"
    flatpak install -y --user "flathub/${BUILDER_APP}"
  fi
  have_ref "$BUILDER_APP" || die "${BUILDER_APP} not available"
  BUILDER=(flatpak run --command=flatpak-builder "$BUILDER_APP")
  ok "using ${BUILDER_APP}"
}

# ------------------------------------------------------------- local vendor --
# ./vendor (gitignored) is what the "Quick dev loop" cargo commands use:
# .cargo/config.toml redirects crates.io to it, so builds and tests work
# offline. The Flatpak build does not need it — flatpak-builder downloads the
# checksummed crates listed in the manifest instead — but install.sh keeps
# both in sync with Cargo.lock. Vendoring runs from a scratch copy of just the
# lock files: with the project's .cargo/config.toml in place, cargo would try
# to fetch crates.io *from vendor itself*.
ensure_vendor() {
  local want have scratch
  want="$(sha256sum Cargo.lock | cut -d' ' -f1)"
  have="$(cat .cargo/vendor-stamp 2>/dev/null || true)"
  if [ -d vendor ] && [ "$want" = "$have" ]; then
    ok "vendor/ matches Cargo.lock"
    return
  fi
  step "Vendoring crates into ./vendor (one-off, needed when Cargo.lock changes)"
  scratch="$SCRIPT_DIR/.vendor-scratch"
  rm -rf "$scratch" && mkdir -p "$scratch"
  cp Cargo.toml Cargo.lock "$scratch/"
  if flatpak run --devel --share=network --command=bash \
       --env=FLATPAK_ENABLE_SDK_EXT=rust-stable --filesystem=home "$SDK" \
       -c "cd '$scratch' && export PATH=/usr/lib/sdk/rust-stable/bin:\$PATH CARGO_HOME=/tmp/cargo-home && cargo vendor '$SCRIPT_DIR/vendor' >/dev/null"; then
    rm -rf "$scratch"
    printf '%s\n' "$want" > .cargo/vendor-stamp
    command -v python3 >/dev/null 2>&1 ||
      die "python3 is needed to refresh the manifest's crate list"
    step "Refreshing the manifest's crate list from Cargo.lock"
    python3 build-aux/gen-cargo-sources.py
    ok "vendored — commit the manifest together with Cargo.lock"
  else
    rm -rf "$scratch"
    warn "could not refresh ./vendor (offline?) — the Flatpak build still uses the crate list already in the manifest; go online after any Cargo.lock change"
  fi
}

# ------------------------------------------------------ GNOME entry sanity --
# flatpak rewrites Exec= to "<flatpak binary> run …". When the build ran inside
# the org.flatpak.Builder sandbox, that binary is /app/bin/flatpak — a path that
# does not exist on the host. GLib silently skips any desktop entry whose
# executable is missing, so the app never appears in the GNOME app grid. Point
# it at the real flatpak instead.
ensure_host_exec() {
  local dir desktop want have
  dir="$(flatpak info --user --show-location "$APP_ID" 2>/dev/null)" || return 0
  desktop="$dir/export/share/applications/$APP_ID.desktop"
  [ -f "$desktop" ] || return 0
  want="$(command -v flatpak)"
  if grep -q '^Exec=/app/bin/flatpak ' "$desktop"; then
    warn "desktop Exec pointed into the build sandbox — repointing at ${want}"
    sed -i "s|^Exec=/app/bin/flatpak run |Exec=${want} run |" "$desktop"
    ok "desktop Exec repaired"
  fi
  have="$(sed -n 's/^Exec=\([^ ]*\) .*/\1/p' "$desktop" | head -1)"
  if [ -n "$have" ] && [ ! -x "$have" ]; then
    warn "desktop Exec '${have}' is not executable here — the app grid may skip it"
  fi
}

# Does the desktop-entry machinery GNOME itself uses list the app?
gnome_lists_app() {
  python3 - "$APP_ID" <<'PY' >/dev/null 2>&1
import sys, gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio
want = sys.argv[1] + ".desktop"
sys.exit(0 if any((a.get_id() or "") == want for a in Gio.AppInfo.get_all()) else 1)
PY
}

# Undo the directory parking done by main() — also wired to the EXIT trap so
# a failed build never leaves ./target or ./vendor behind in the stash.
# Defined at top level (not inside main) so the trap sees it regardless of
# function scope.
restore_parked() {
  local d
  for d in target vendor; do
    if [ -d ".$d-installer-stash" ] && [ ! -d "$d" ]; then
      mv ".$d-installer-stash" "$d"
    fi
  done
  return 0
}

# ------------------------------------------------------------------ build ----
main() {
  command -v flatpak >/dev/null 2>&1 || die \
    "flatpak not found — install it with your package manager (e.g. 'sudo apt install flatpak' or 'sudo dnf install flatpak') and re-run ./install.sh"

  [ -f "$MANIFEST" ] || die "manifest not found: $MANIFEST (run this script from the project root)"

  step "Checking prerequisites"
  ensure_flathub
  ensure_runtime "$RUNTIME" "GNOME runtime 50"
  ensure_runtime "$SDK" "GNOME SDK 50"
  ensure_extension "${SDK_EXT%//*}" "${SDK_EXT##*//}"
  pick_builder
  ensure_vendor

  # The manifest copies the whole project directory as its source. Park
  # things that must not travel: ./target (slow, and it confuses the
  # in-sandbox build) and ./vendor (the build gets its crates from the
  # manifest's checksummed list; mixing the two layouts would confuse cargo).
  # The manifest's exclude-dirs says the same, but flatpak-builder versions in
  # the wild ignore that key — so this is the mechanism that actually works.
  for d in target vendor; do
    if [ -d "$d" ]; then
      step "Parking ./$d so it is not copied into the build"
      rm -rf ".${d}-installer-stash"
      mv "$d" ".${d}-installer-stash"
    fi
  done
  trap 'restore_parked' EXIT

  step "Building ${APP_ID} (release, offline; crates from static.crates.io per manifest)"
  "${BUILDER[@]}" --user --force-clean --repo="$REPO_DIR" --install builddir "$MANIFEST"
  ok "built and installed"

  restore_parked
  trap - EXIT

  step "Verifying the GNOME integration"
  local exports="${XDG_DATA_HOME:-$HOME/.local/share}/flatpak/exports"
  local desktop="${exports}/share/applications/${APP_ID}.desktop"
  local icon="${exports}/share/icons/hicolor/scalable/apps/${APP_ID}.svg"
  [ -e "$desktop" ] || die "no desktop entry in $exports — the app will not appear in the app grid"
  ok "desktop entry: ${desktop}"
  if [ -e "$icon" ]; then
    ok "icon: ${icon}"
  else
    warn "icon not exported — the grid will show a generic tile"
  fi
  local metainfo="${exports}/share/metainfo/${APP_ID}.metainfo.xml"
  if [ -e "$metainfo" ]; then
    ok "appstream metadata: ${metainfo} (GNOME Software can describe the app)"
  else
    warn "no metainfo — GNOME Software will show the app without details"
  fi
  ensure_host_exec
  command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database "${exports}/share/applications" 2>/dev/null || true
  if command -v python3 >/dev/null 2>&1 && gnome_lists_app; then
    ok "GNOME lists the app — it will appear in the app grid as ${B}Weather${N}"
  else
    warn "GNOME's app list does not include it yet — log out and in, or run:"
    warn "  flatpak uninstall --user $APP_ID && flatpak install --user $REPO_DIR $APP_ID"
  fi

  cat <<EOF

${B}Installed.${N} Launch it with any of:
  • ${B}flatpak run ${APP_ID}${N}
  • ${B}gtk-launch ${APP_ID}${N}
  • the GNOME app grid / Activities search, where it shows up as
    ${B}Weather${N} with the blue gradient icon.

GNOME caches the app list, so a freshly installed app can take a moment to
appear; if it is missing, press Super and search for "Weather", or log out and
back in to force the shell to re-scan.

EOF
}

# -------------------------------------------------------------- entrypoint --
case "${1:-}" in
  -h|--help) usage ;;
  --uninstall) do_uninstall "${2:-}" ;;
  --purge) do_uninstall --purge ;;
  "") main ;;
  --launch)
    main
    step "Launching ${APP_ID}"
    exec flatpak run "$APP_ID"
    ;;
  *) die "unknown option: $1 (try --help)" ;;
esac
