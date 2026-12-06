#!/usr/bin/env bash
# Prepares an Ubuntu 24.04 host for direct-host (no Firecracker microVM, runsIn: "host")
# execution as a non-root user with optional passwordless sudo, Docker, dev tools, and the
# machine daemon running under systemd --user with linger enabled.
#
# Usage: scripts/runner/host-setup-direct.sh [options]
#   --user <name>            Non-root daemon user (default: agent)
#   --sudo                   Grant passwordless sudo in /etc/sudoers.d/<user> (default)
#   --no-sudo                Do not configure passwordless sudo
#   --docker                 Install Docker and add <user> to the docker group (default)
#   --no-docker              Skip Docker installation and docker group membership
#   --work-root <dir>        Daemon work_root directory (default: /srv/runner/runs)
#   --daemon-version <ver>   Daemon release version or "latest" (default: latest)
#   --dry-run                Print planned actions and starter config without modifying anything
#   -h, --help               Show this help text
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
log() { printf '==> %s\n' "$*"; }
usage() { awk 'NR == 1 { next } !/^#/ { exit } { sub(/^# ?/, ""); print }' "$0"; }

USER_NAME="agent"
ENABLE_SUDO=1
ENABLE_DOCKER=1
WORK_ROOT="/srv/runner/runs"
DAEMON_VERSION="latest"
DRY_RUN=0

opt_value() {
  [ $# -ge 2 ] && [ -n "$2" ] || die "$1 needs a value"
  printf '%s' "$2"
}

while [ $# -gt 0 ]; do
  case "$1" in
    -h | --help)
      usage
      exit 0
      ;;
    --user)
      USER_NAME="$(opt_value "$@")"
      shift 2
      ;;
    --sudo)
      ENABLE_SUDO=1
      shift
      ;;
    --no-sudo)
      ENABLE_SUDO=0
      shift
      ;;
    --docker)
      ENABLE_DOCKER=1
      shift
      ;;
    --no-docker)
      ENABLE_DOCKER=0
      shift
      ;;
    --work-root)
      WORK_ROOT="$(opt_value "$@")"
      shift 2
      ;;
    --daemon-version)
      DAEMON_VERSION="$(opt_value "$@")"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -*)
      die "unknown option: $1"
      ;;
    *)
      die "unexpected argument: $1"
      ;;
  esac
done

# Validate option values before doing any work.
[[ "$USER_NAME" =~ ^[a-z_][a-z0-9_-]{0,31}$ ]] || die "invalid --user: $USER_NAME"
[[ "$USER_NAME" != "root" ]] || die "--user must be non-root (Claude Code --permission-mode bypassPermissions refuses root, and the daemon uses systemd --user)"
[[ "$WORK_ROOT" == /* && "$WORK_ROOT" != "/" ]] || die "--work-root must be an absolute non-root path: $WORK_ROOT"
[[ ! "$WORK_ROOT" =~ [[:space:]] ]] || die "--work-root must not contain whitespace: $WORK_ROOT"
DAEMON_VERSION="${DAEMON_VERSION#v}"
[[ "$DAEMON_VERSION" == "latest" || "$DAEMON_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--daemon-version must be latest or x.y.z: $DAEMON_VERSION"

read_slug() {
  local pj="$root/product.json"
  [ -f "$pj" ] || die "missing $pj"
  if command -v jq >/dev/null 2>&1; then
    jq -er '.slug | strings' "$pj" || die "no slug in $pj"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import json, sys; d = json.load(open(sys.argv[1])); s = d.get("slug"); assert isinstance(s, str) and s; print(s)' "$pj" || die "no slug in $pj"
  else
    local s
    s="$(sed -nE 's/.*"slug"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/p' "$pj" | head -n 1)"
    [ -n "$s" ] || die "no slug in $pj"
    printf '%s\n' "$s"
  fi
}

SLUG="$(read_slug)"
NODE_VERSION="24.22.2"
RUSTUP_VERSION="1.29.3"
SCCACHE_VERSION="0.19.0"
HOST_NAME="$(hostname -s 2>/dev/null || hostname 2>/dev/null || printf 'linux-host')"

APT_PACKAGES=(
  build-essential pkg-config cmake
  git gh jq ripgrep sqlite3
  curl ca-certificates unzip zip zstd xz-utils bzip2 gnupg
  sudo python3 python3-pip python3-venv openssh-client
  less tree file procps psmisc htop fd-find unattended-upgrades
)
if [ "$ENABLE_DOCKER" -eq 1 ]; then
  APT_PACKAGES+=(docker.io docker-buildx)
fi

starter_daemon_toml() {
  local work_root="$1"
  cat <<EOF
# Direct-host daemon config (runsIn: "host", direct execution without VMs).
# Keep mode 600 and update server_url before starting the service.
server_url = "https://<your-server-host>"
token_file = "~/.config/${SLUG}/production/machine-token"
name = "${HOST_NAME}"
labels = ["linux", "host"]
work_root = "${work_root}"
max_parallel_runs = 2
keep_runs_hours = 72
min_free_gb = 10
stall_minutes = 5

[runtimes.claude]
kind = "claude"

[runtimes.codex]
kind = "codex"

# [runtimes.antigravity]
# kind = "antigravity"
EOF
}

print_next_steps() {
  local user_home="$1" config_file="$2" daemon_bin="$3"
  cat <<EOF

Next steps (register as a personal computer and start the daemon):
  1. In the app, open Settings -> 电脑 -> 添加电脑 and register this machine as your personal computer (我的电脑).
  2. Save the issued machine token on this host with mode 0600:
       sudo -u ${USER_NAME} mkdir -p -m 700 ${user_home}/.config/${SLUG}/production
       # write token to ${user_home}/.config/${SLUG}/production/machine-token (chmod 600)
  3. Edit ${config_file} and set server_url (and token_file / name if different).
     Note: [vm] is intentionally omitted so runs execute directly on the host (runsIn: "host").
  4. Sign in to the CLIs and GitHub as ${USER_NAME} (use an interactive login session, e.g. ssh ${USER_NAME}@<host>):
       claude
       codex login --device-auth
       gh auth login
  5. Verify and install the systemd --user service as ${USER_NAME}:
       ${daemon_bin} doctor
       ${daemon_bin} install-service
       systemctl --user status ${SLUG}-daemon
EOF
}

if [ "$DRY_RUN" -eq 1 ]; then
  planned_home="/home/${USER_NAME}"
  planned_config="${planned_home}/.config/${SLUG}/daemon.toml"
  planned_bin="${planned_home}/.local/bin/${SLUG}-daemon"
  log "dry-run: direct-host Linux setup plan (no changes will be made)"
  printf '  mode:           direct host (runsIn: "host", no [vm])\n'
  printf '  user:           %s (non-root)\n' "$USER_NAME"
  if [ "$ENABLE_SUDO" -eq 1 ]; then
    printf '  sudo:           enabled -> write /etc/sudoers.d/%s (%s ALL=(ALL) NOPASSWD:ALL, mode 0440) and validate with visudo -cf\n' "$USER_NAME" "$USER_NAME"
  else
    printf '  sudo:           disabled (--no-sudo; skip /etc/sudoers.d/%s)\n' "$USER_NAME"
  fi
  if [ "$ENABLE_DOCKER" -eq 1 ]; then
    printf '  docker:         enabled -> install docker.io docker-buildx, enable docker.service, usermod -aG docker %s\n' "$USER_NAME"
  else
    printf '  docker:         disabled (--no-docker; skip Docker packages and docker group)\n'
  fi
  printf '  linger:         loginctl enable-linger %s\n' "$USER_NAME"
  printf '  work_root:      %s (owner %s:%s, mode 0750)\n' "$WORK_ROOT" "$USER_NAME" "$USER_NAME"
  printf '  packages:       %s\n' "${APT_PACKAGES[*]}"
  printf '  node:           v%s (official tarball + SHASUMS256.txt -> /usr/local)\n' "$NODE_VERSION"
  printf '  bun:            install to /usr/local/bin/bun\n'
  printf '  rustup:         v%s -> %s/.cargo/bin (with stable minimal toolchain)\n' "$RUSTUP_VERSION" "$planned_home"
  printf '  sccache:        v%s -> /usr/local/bin/sccache\n' "$SCCACHE_VERSION"
  printf '  npm globals:    @anthropic-ai/claude-code @openai/codex\n'
  printf '  daemon:         scripts/runner/install-daemon.sh --owner %s --version %s -> %s\n' "$USER_NAME" "$DAEMON_VERSION" "$planned_bin"
  printf '  starter config: %s (mode 0600, if absent)\n' "$planned_config"
  printf '\n--- %s ---\n' "$planned_config"
  starter_daemon_toml "$WORK_ROOT"
  print_next_steps "$planned_home" "$planned_config" "$planned_bin"
  exit 0
fi

# Real execution checks.
[[ "$(uname -s)" == "Linux" ]] || die "direct host setup supports Ubuntu 24.04 Linux only (use --dry-run to preview)"
[[ $EUID -eq 0 ]] || die "run as root (for example: sudo bash $0)"
command -v apt-get >/dev/null 2>&1 || die "apt-get is required (Ubuntu 24.04 LTS)"

if [ -r /etc/os-release ]; then
  # shellcheck disable=SC1091
  . /etc/os-release
  if [[ "${ID:-}" != "ubuntu" || "${VERSION_ID:-}" != "24.04" ]]; then
    log "warning: tested on Ubuntu 24.04; detected ${ID:-unknown} ${VERSION_ID:-unknown}"
  fi
fi

dpkg_arch="$(dpkg --print-architecture)"
case "$dpkg_arch" in
  amd64)
    node_arch="x64"
    rust_target="x86_64-unknown-linux-gnu"
    rustup_sum="b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55"
    sccache_arch="x86_64"
    sccache_sum="aa73c7270c997894038c0d8f0d297865f57569e1687883322bc431713d4bb9dd"
    ;;
  arm64)
    node_arch="arm64"
    rust_target="aarch64-unknown-linux-gnu"
    rustup_sum="9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282"
    sccache_arch="aarch64"
    sccache_sum="3e47fc4a71b1ddd1b4294a0de9d34498922fdf41e3cd0bda5df3954e3d6deb9d"
    ;;
  *)
    die "unsupported architecture: $dpkg_arch"
    ;;
esac

log "packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -yq --no-install-recommends "${APT_PACKAGES[@]}"
if [ ! -e /usr/local/bin/fd ] && command -v fdfind >/dev/null 2>&1; then
  ln -s /usr/bin/fdfind /usr/local/bin/fd
fi
if [ "$ENABLE_DOCKER" -eq 1 ]; then
  systemctl enable --now docker
fi

log "node ${NODE_VERSION}"
if [[ "$(/usr/local/bin/node --version 2>/dev/null || true)" != v24.* ]]; then
  tmp="$(mktemp -d)"
  node_tar="node-v${NODE_VERSION}-linux-${node_arch}.tar.xz"
  curl -fsSL -o "$tmp/$node_tar" "https://nodejs.org/dist/v${NODE_VERSION}/${node_tar}"
  curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/SHASUMS256.txt" | grep " ${node_tar}\$" >"$tmp/SHASUMS256.txt"
  (cd "$tmp" && sha256sum -c SHASUMS256.txt)
  tar -xJf "$tmp/$node_tar" -C /usr/local --strip-components=1 --no-same-owner
  rm -rf "$tmp"
fi
/usr/local/bin/node --version

log "bun"
if [ ! -x /usr/local/bin/bun ]; then
  curl -fsSL https://bun.sh/install | BUN_INSTALL=/usr/local bash -s -- bun-v1.3.10
fi
/usr/local/bin/bun --version

log "coding CLIs"
/usr/local/bin/npm install -g --no-fund --no-audit @anthropic-ai/claude-code @openai/codex

log "sccache ${SCCACHE_VERSION}"
if [[ "$(/usr/local/bin/sccache --version 2>/dev/null || true)" != "sccache ${SCCACHE_VERSION}"* ]]; then
  tmp="$(mktemp -d)"
  sc_dir="sccache-v${SCCACHE_VERSION}-${sccache_arch}-unknown-linux-musl"
  curl -fsSL -o "$tmp/${sc_dir}.tar.gz" "https://github.com/mozilla/sccache/releases/download/v${SCCACHE_VERSION}/${sc_dir}.tar.gz"
  echo "${sccache_sum}  $tmp/${sc_dir}.tar.gz" | sha256sum -c -
  tar -xzf "$tmp/${sc_dir}.tar.gz" -C "$tmp" --no-same-owner
  install -m 755 "$tmp/${sc_dir}/sccache" /usr/local/bin/sccache
  rm -rf "$tmp"
fi
/usr/local/bin/sccache --version

log "user ${USER_NAME}"
id "$USER_NAME" >/dev/null 2>&1 || useradd --create-home --shell /bin/bash "$USER_NAME"
USER_HOME="$(getent passwd "$USER_NAME" | cut -d: -f6)"
[ -n "$USER_HOME" ] || die "could not resolve home directory for $USER_NAME"

if [ -s /root/.ssh/authorized_keys ] && [ ! -e "$USER_HOME/.ssh/authorized_keys" ]; then
  install -d -o "$USER_NAME" -g "$USER_NAME" -m 700 "$USER_HOME/.ssh"
  install -o "$USER_NAME" -g "$USER_NAME" -m 600 /root/.ssh/authorized_keys "$USER_HOME/.ssh/authorized_keys"
fi

if [ "$ENABLE_SUDO" -eq 1 ]; then
  tmp_sudo="$(mktemp)"
  printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$USER_NAME" >"$tmp_sudo"
  chmod 0440 "$tmp_sudo"
  visudo -cf "$tmp_sudo"
  install -o root -g root -m 0440 "$tmp_sudo" "/etc/sudoers.d/$USER_NAME"
  rm -f "$tmp_sudo"
  visudo -cq
fi

if [ "$ENABLE_DOCKER" -eq 1 ]; then
  usermod -aG docker "$USER_NAME"
fi

loginctl enable-linger "$USER_NAME"

log "rustup ${RUSTUP_VERSION} for ${USER_NAME}"
if [ ! -x "$USER_HOME/.cargo/bin/rustup" ]; then
  tmp="$(mktemp -d)"
  chmod 755 "$tmp"
  curl -fsSL -o "$tmp/rustup-init" "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${rust_target}/rustup-init"
  echo "${rustup_sum}  $tmp/rustup-init" | sha256sum -c -
  chmod 755 "$tmp/rustup-init"
  su -s /bin/bash "$USER_NAME" -c \
    "HOME='$USER_HOME' CARGO_HOME='$USER_HOME/.cargo' RUSTUP_HOME='$USER_HOME/.rustup' '$tmp/rustup-init' -y --default-toolchain stable --profile minimal"
  rm -rf "$tmp"
fi

log "work_root ${WORK_ROOT}"
install -d -o "$USER_NAME" -g "$USER_NAME" -m 0750 "$WORK_ROOT"

log "daemon"
PATH="$USER_HOME/.cargo/bin:/usr/local/bin:$PATH" "$here/install-daemon.sh" --owner "$USER_NAME" --version "$DAEMON_VERSION"

config_dir="$USER_HOME/.config/${SLUG}"
config_file="$config_dir/daemon.toml"
daemon_bin="$USER_HOME/.local/bin/${SLUG}-daemon"

install -d -o "$USER_NAME" -g "$USER_NAME" -m 0700 "$USER_HOME/.config" "$config_dir"
if [ ! -f "$config_file" ]; then
  tmp_cfg="$(mktemp)"
  starter_daemon_toml "$WORK_ROOT" >"$tmp_cfg"
  install -o "$USER_NAME" -g "$USER_NAME" -m 0600 "$tmp_cfg" "$config_file"
  rm -f "$tmp_cfg"
  log "wrote starter config: $config_file"
else
  log "kept existing config: $config_file"
fi

print_next_steps "$USER_HOME" "$config_file" "$daemon_bin"
