# Run your own server

中文版：[SELF-HOSTING.zh.md](SELF-HOSTING.zh.md).

Every team runs its own server, and so does a person who uses the app alone: there is no hosted
service. The server is a Cloudflare Worker with Durable Objects, a D1 database and an R2 bucket,
on your own Cloudflare account. You set it up once from a Linux machine with the scripts in this
repository; the app on your Mac or Windows computer then signs in to it.

Part 1 takes you from a fresh Ubuntu machine and a Cloudflare account to the app signed in and
this computer working for your AI members. Part 2 is for a team that also runs AI members on a
Linux host in microVMs; Part 3 is for running AI members directly on your own high-privilege Linux
computer without VMs. Skip Parts 2 and 3 when your own Mac or Windows computer is enough.

Only Ubuntu (24.04 LTS) is supported for running these scripts. They also run on macOS, but this
guide does not cover it.

| What you get | Where |
| --- | --- |
| The server: Worker `chat-api-prod`, D1 database `chat-prod`, R2 bucket `chat-files-prod` | your Cloudflare account |
| The server address `https://chat-api-prod.<your-subdomain>.workers.dev` | `~/.config/team-chat/ops/deploy/servers.json` |
| The deploy config of your server | `~/.config/team-chat/ops/deploy/server.wrangler.jsonc` |
| The server's secrets and your owner token | `~/.config/team-chat/production/` (folder mode 700, files mode 600) |

`<your-subdomain>` and every other `<...>` below is a placeholder: use your own value.

## Part 1. Your server

### What you need

- A machine with Ubuntu 24.04 LTS where you can use `sudo`: a spare computer, a virtual
  machine or a small cloud server. Nothing keeps running on it after the setup; it is where you
  run the scripts and keep the secret files. Keep it, or copy its two folders (table above)
  somewhere safe: later updates of the server run from there.
- A Cloudflare account (the free plan is enough to start).
- A Mac (Apple silicon, macOS 13 or later) or a Windows 10/11 computer for the app.
- For your AI members to work on that computer: Claude Code or Codex, installed and signed in
  there.

### 1. Install the tools on Ubuntu

```sh
sudo apt-get update
sudo apt-get install -y git curl jq openssl unzip ca-certificates
# Node.js 22 or later (wrangler needs it; Ubuntu's own package is older)
curl -fsSL https://deb.nodesource.com/setup_22.x -o /tmp/nodesource_setup.sh
sudo -E bash /tmp/nodesource_setup.sh
sudo apt-get install -y nodejs
# bun 1.3
curl -fsSL https://bun.sh/install | bash -s bun-v1.3.10
exec "$SHELL" -l      # a new shell, so bun is on PATH
```

Check: `node --version` prints v22 or later, `bun --version` prints 1.3.10, and `jq --version`
works.

### 2. Get the code

Deploy the same version as the app you will install: the newest release.

```sh
git clone https://github.com/Joye-Co/team-chat.git
cd team-chat
git checkout "$(git describe --tags --abbrev=0 origin/main)"   # the newest release tag, v<version>
bun install --frozen-lockfile
```

Check: `git describe --tags` prints `v<version>`, and `ls server/node_modules/.bin/wrangler`
finds wrangler. The server reports this version at `/v1/health` after the deploy.

### 3. Prepare the Cloudflare account

1. Sign up at <https://dash.cloudflare.com/sign-up> if you have no account.
2. Open **Workers & Pages** in the dashboard once. On a new account it asks you to choose your
   `workers.dev` subdomain: that is `<your-subdomain>` in your server's address.
3. Open **R2 Object Storage** and turn it on. Cloudflare asks for a payment method even for
   the free allowance.
4. Sign wrangler in. On a machine without a browser, use the device sign-in: it prints a link
   and a code that you open on any computer.

   ```sh
   cd server
   bunx wrangler login --device
   bunx wrangler whoami        # check: shows your account
   cd ..
   ```

   Instead of signing in you can use an API token (dashboard, **My Profile › API Tokens ›
   Create Token**) with the account permissions Workers Scripts Edit, D1 Edit, Workers R2
   Storage Edit and Account Settings Read. Give it to wrangler without writing it into your
   shell history:

   ```sh
   read -rs CLOUDFLARE_API_TOKEN && export CLOUDFLARE_API_TOKEN
   ```

When your login has more than one account, also `export CLOUDFLARE_ACCOUNT_ID=<account id>`
(`bunx wrangler whoami` lists them).

### 4. Set up and deploy the server

```sh
scripts/setup-server.sh production --owner-name "<your name>"
```

The script checks each step before it acts, so you can run it again at any time: it repairs
what is missing and changes nothing else. What it does:

| Step | What it creates | Kept in |
| --- | --- | --- |
| 1. prerequisites | nothing; for each missing tool or sign-in it says what to install or run | |
| 2. ops folder | the folder for your deployment details | `~/.config/team-chat/ops/` (or `$TC_OPS_DIR`) |
| 3. D1 and R2 | D1 database `chat-prod` (location hint `oc`), R2 bucket `chat-files-prod` | Cloudflare |
| 4. Worker config | `deploy/server.wrangler.jsonc` with an `env.production` block (Worker name, D1 id, bucket) | ops folder |
| 5. secret files | `admin-secret` (guards the admin routes) | `~/.config/team-chat/production/` |
| 6. deploy | D1 migrations, the Worker with its four Durable Objects and the daily archive cron; the server address in `deploy/servers.json`; then it waits until `/v1/health` reports the version | Cloudflare, ops folder |
| 7. Worker secrets | `ADMIN_SECRET` and `HOOK_SECRET_KEY` (it encrypts the AI 服务 key and hook secrets stored on the server; its file `hook-secret-key` is made here) | Cloudflare, `~/.config/team-chat/production/` |
| 8. first owner | you, as the team's owner, with the default group; your owner token; a sign-in code for the app | `owner-token`, `signin-<id>-<time>.txt` in `~/.config/team-chat/production/` |
| 9. next step | prints your server address, where the sign-in code is, and what to do in the app | |

The script never prints a secret, a token or the sign-in code; it prints the paths of their
files. To use other names, pass `--worker`, `--d1` and `--bucket` on the first run. To use your
own domain instead of `workers.dev`, add the route to the config and pass `--url <base>`.

Check:

```sh
curl https://chat-api-prod.<your-subdomain>.workers.dev/v1/health
# {"ok":true,"version":"<version>"}
bun server/scripts/admin.ts members --env production
# one line: <id>  human  owner  active  <your name>
```

If a step fails, the message says what to do; see also [When something goes wrong](#when-something-goes-wrong).

### 5. Install the app and sign in

1. Download the app of the same version from
   <https://github.com/Joye-Co/team-chat/releases>: the `.dmg` for a Mac, the
   `-setup.exe` for Windows. Install it and open it the first time as
   [INSTALL.md](INSTALL.md) describes (steps 2 and 3, or [Windows](INSTALL.md#windows)).
2. On the sign-in screen, choose **使用其他服务器…** and enter your server address,
   `https://chat-api-prod.<your-subdomain>.workers.dev`.
3. On Ubuntu, show your newest sign-in code:
   `cat "$(ls -t ~/.config/team-chat/production/signin-*.txt | head -n 1)"`
   (the path is the last thing step 4 printed; older files hold codes already used). Type it into the **邀请码** field and click
   **加入**.

The code works once and for 7 days. For a new one, run
`scripts/setup-server.sh production --sign-in-code`.

Check: the app opens as you, with your team's default group. 设置 › 电脑 is there.

### 6. Let your AI members work on this computer

1. Install Claude Code or Codex on this computer and sign in to it, so that `claude --version`
   or `codex --version` works in a terminal.
2. In the app open **设置 › 电脑** and click **用这台电脑**. The app registers this computer
   with your server as your own computer, writes the background service's config and token and
   starts it (launchd on a Mac, a scheduled task on Windows). It updates the service with the
   app. Its card in **团队管理 › 电脑** then checks three lines: the service runs, a CLI was
   found, and it is signed in; a missing line says what to do. Details:
   [INSTALL.md, Let AI members work on your computer](INSTALL.md#let-ai-members-work-on-your-computer).

AI members on your own computer push code and open pull requests with your own git and GitHub
sign-in on it (`gh auth login`, an SSH key or the keychain), as you do; there is nothing to set
up in the app.

Check: the computer is in the list in 设置 › 电脑 and online, with all three lines fine. On Ubuntu,
`bun server/scripts/admin.ts machines --env production` shows it as `healthy`.

### 7. Your first AI member

In **团队管理 › 成员**, click **添加 AI 成员**, choose **在电脑上工作** and its 运行方式, let it work
on this computer (or 任意一台空闲电脑), then @
it in a topic of your group and give it something to do. [ONBOARDING.zh.md](ONBOARDING.zh.md)
explains the app.

To bring people in, make an invite code for each in the app (团队管理 › 成员), or on Ubuntu:
`bun server/scripts/admin.ts invite --env production --name <name>` (it writes the code to a
file and prints the path). They install the app from the releases page and sign in with your
server address and their code.

### Update the server

Keep the server at the version of the app: update it when a new release comes out.

```sh
cd team-chat
git fetch --tags origin
git checkout "$(git describe --tags --abbrev=0 origin/main)"
bun install --frozen-lockfile
scripts/setup-server.sh production
```

It deploys the new version (D1 migrations first) and leaves everything else as it is.
`scripts/deploy-server.sh production` does the deploy alone.

The app asks your server for its updates, and invite links download the app from it. Your
server has app files only when you give them to it; until then, people update by downloading
the new version from the releases page. To give your server the files of a release, install the
GitHub CLI (`sudo apt-get install -y gh`, then `gh auth login`) and run
`scripts/release.sh <version> --env production --reupload`: it downloads the DMG and the Windows
installer of that release, checks them against the release's SHA-256 digests and uploads them
with your admin secret.

### Keep these safe

| File | Why |
| --- | --- |
| `~/.config/team-chat/production/hook-secret-key` | Without it, the AI 服务 key and the hook secrets stored on the server cannot be read: an owner enters the key again and every hook is made again. The script never replaces this secret on the Worker. |
| `~/.config/team-chat/production/admin-secret` | Guards the admin routes. If you lose it, run the setup again: it makes a new one and puts it on the Worker. |
| `~/.config/team-chat/production/owner-token` | Lets the scripts act as you (`admin.ts`, `--sign-in-code`). The scripts cannot make a new one once the owner exists, so a lost file means doing those things in the app instead. |
| `~/.config/team-chat/ops/` | Your deploy config and server address. |

To run updates from another machine, copy both folders there (`scp -r`, keep the modes).

[RUNBOOK.md](RUNBOOK.md) covers backups (the daily archive to R2), restore, rollback and
rotating secrets. [ENVIRONMENTS.md](ENVIRONMENTS.md) explains the ops folder, the secret files
and a staging server next to production (`scripts/setup-server.sh staging`).

### When something goes wrong

| What you see | What to do |
| --- | --- |
| `missing: ...` at step 1 | Install what it names, then run the script again. |
| `wrangler is not signed in` | Step 3.4. With an API token, check that it is exported in this shell. |
| `your Cloudflare login has N accounts` | `export CLOUDFLARE_ACCOUNT_ID=<id>` and run again. |
| `could not create R2 bucket` | Turn R2 on in the dashboard (step 3.3). |
| `deployed, but wrangler printed no workers.dev address` | Your account has no `workers.dev` subdomain yet (step 3.2), or you use your own domain: run again with `--url <base>`. |
| `could not make the first owner` right after the first deploy | A new secret can take a moment to arrive: run the script again in a minute. |
| `this server has an owner already` | The owner was made from another machine: copy its `~/.config/team-chat/production/` folder here. |
| Saving the AI 服务 in the app fails with `the Worker secret HOOK_SECRET_KEY is not set on this server` (older servers: `hooks are not configured on this server`) | The Worker has no `HOOK_SECRET_KEY`: run `scripts/setup-server.sh production`. |
| Saving or testing the AI 服务 fails with `the saved API key cannot be read` | `HOOK_SECRET_KEY` changed and the stored key no longer opens: enter the key again in AI 服务. |
| The app says 连不上服务器 | Check the address (with `https://`) and `curl <address>/v1/health`. |
| `/v1/health reports <x>, expected <y>` | The deploy did not take effect yet, or failed: run `scripts/deploy-server.sh production` again and read its output. |

Logs of the server: `cd server && bunx wrangler -c wrangler.deploy.jsonc tail --env production`
(after a deploy, which writes `wrangler.deploy.jsonc`).

## Part 2. A Linux host for the team's AI members

A team can run its AI members on one Linux host instead of on people's computers. Each run's
CLI then runs in its own Firecracker microVM ([machine-protocol.md](machine-protocol.md#microvm-runs-vm-linux)),
and people who sign in with an invite code use these AI members without setting up a computer.

### What it needs

- Ubuntu 24.04 LTS on x86_64, with root access over SSH.
- KVM: a bare-metal server, or a virtual machine with nested virtualization. Check:
  `ls -l /dev/kvm` exists, and `grep -Ecw 'vmx|svm' /proc/cpuinfo` is more than 0.
- Memory: each running VM may use up to 4 GiB (`[vm] mem_mib`); plan for that times the runs
  you allow at once (`max_parallel_runs`). The daemon refuses a new run when the free memory
  does not cover one more VM above a fifth of the memory kept free.
- Disk: the base image (a few GB), 32 GB of sparse scratch space per running VM, each topic's
  working folder, and each repository's dependency caches and tools in `<work_root>/caches`
  (shared by all AI members and topics of that repository; when the disk runs low the least
  recently used go first, with no size limit per member). A Rust repository's caches can take
  tens of GB. Start with 200 GB free.
- Your server from Part 1, and the Ubuntu machine with its `~/.config/team-chat/production/`.

### Install

1. **Host setup**, as root on the host:

   ```sh
   git clone https://github.com/Joye-Co/team-chat.git /root/team-chat
   cd /root/team-chat && git checkout v<version>      # the version of your server, or main
   bash scripts/runner/host-setup.sh
   ```

   It installs the system packages, Docker, Firecracker and jailer (checked against their
   SHA-256), the `runner` user (groups kvm and docker, lingering on), the daemon of the newest
   release for that user (`scripts/runner/install-daemon.sh`, checked against the release's
   SHA-256, in `~runner/.local/bin/team-chat-daemon`), `/srv/runner` for images
   and VMs, IP forwarding, the NFS server, the VMs' firewall (`runner-vm-net.service`) and the
   root helper `/usr/local/sbin/runner-vm` that the daemon may run with sudo. It copies root's
   SSH keys to the `runner` user. It is safe to run again.
2. **Guest kernel.** The daemon boots `/srv/runner/kernels/vmlinux`, an uncompressed kernel with
   virtio block, virtio-vsock, overlayfs and the NFS client. No script in this repository
   makes it. A starting point is a Firecracker CI kernel (see Firecracker's getting-started
   guide, "Running Firecracker"): put it there as `vmlinux`, owned by `runner`. Step 5 shows
   whether it boots.
3. **Base image**, as root: `bash scripts/runner/build-base-image.sh`. It builds
   `scripts/runner/base-image/Dockerfile` (Ubuntu with git, Node, Claude Code, Codex, gh and
   more) into `/srv/runner/images/base-<date>.ext4` and points `base.ext4` at it.
4. **The daemon and the runner's checkout**, as runner (`ssh runner@<host>`; the rest of Part 2
   runs as runner unless it says root). Step 1 installed the daemon as
   `~/.local/bin/team-chat-daemon`. Get the code for the scripts the next steps use, and check
   the daemon:

   ```sh
   git clone https://github.com/Joye-Co/team-chat.git ~/team-chat
   cd ~/team-chat && git checkout v<version>      # the version of your server, or main
   ~/.local/bin/team-chat-daemon example-config | head -n 3   # check: it runs and prints the example config
   ```

   Step 1 installs the newest release. For another version run
   `bash ~/team-chat/scripts/runner/install-daemon.sh --version <x.y.z>`: it downloads that
   release's Linux daemon, checks its SHA-256 and puts it in the same place.

   Only when the release has no Linux daemon (releases before 1.3.0) or the host is not x86_64,
   step 1 warns that the daemon is not installed. Then build it from source on the host:

   ```sh
   curl --proto '=https' -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
   . "$HOME/.cargo/env"
   cd ~/team-chat
   out="$(scripts/build-daemon.sh)"   # rustup installs the toolchain of rust-toolchain.toml
   mkdir -p ~/.local/bin
   install -m 755 "$out" ~/.local/bin/team-chat-daemon.new
   mv -f ~/.local/bin/team-chat-daemon.new ~/.local/bin/team-chat-daemon
   ```
5. **Boot check**: `bash ~/team-chat/scripts/runner/boot-test.sh`. Expected: `vm-init: ready`,
   a line per tool with its version, and `firecracker exited after` a few seconds. A kernel
   that lacks something stops here with a kernel panic in the output.
6. **Register the host as a computer of the team.** On the Ubuntu machine of Part 1:

   ```sh
   bun server/scripts/admin.ts machine --env production --name <host name> --labels linux,vm
   ```

   It writes the machine token to `~/.config/team-chat/production/machine-<name>-<id>.token`
   and prints its path. Copy it to the host without showing it:

   ```sh
   ssh runner@<host> 'mkdir -p -m 700 ~/.config/team-chat/production'
   scp ~/.config/team-chat/production/machine-<name>-<id>.token runner@<host>:.config/team-chat/production/machine-token
   ssh runner@<host> 'chmod 600 ~/.config/team-chat/production/machine-token'
   ```

7. **CLI sign-ins.** As root, install Node.js 22 (the NodeSource lines of Part 1 step 1) and
   the CLIs: `npm install -g @anthropic-ai/claude-code @openai/codex`. Then as runner sign in:
   run `claude` and follow its sign-in, and `codex login --device-auth` (or sign them in from
   the app, 团队管理 › 订阅账号). These sign-ins are never shared with the VMs: each run gets a
   copy it cannot use to change them (Codex: without the refresh token; the host refreshes it),
   and session records stay with each topic's working folder. For Claude Code, a
   long-lived token is best: run `claude setup-token` as runner and give its token to the host
   as an API key named `CLAUDE_CODE_OAUTH_TOKEN` (团队管理 › 订阅账号, for all members); without
   it each run gets the host's current access token.
8. **Config**, as runner: `team-chat-daemon example-config > ~/.config/team-chat/daemon.toml`,
   then edit it:

   ```toml
   server_url = "https://chat-api-prod.<your-subdomain>.workers.dev"
   token_file = "~/.config/team-chat/production/machine-token"
   name = "<host name>"
   labels = ["linux", "vm"]
   work_root = "/srv/runner/daemon"
   max_parallel_runs = 4

   [runtimes.claude]
   kind = "claude"

   [runtimes.codex]
   kind = "codex"

   [vm]
   kernel = "/srv/runner/kernels/vmlinux"
   rootfs = "/srv/runner/images/base.ext4"
   ```

9. **Start it**, as runner:

   ```sh
   ~/.local/bin/team-chat-daemon doctor            # exit code 0: nothing wrong
   ~/.local/bin/team-chat-daemon install-service   # systemd user service team-chat-daemon.service
   ```

### Give AI members a GitHub account

The AI members on this host push code and open pull requests for everyone with one GitHub
account: a machine account that an administrator signs in to once, on the host. The product
stores no GitHub credentials. The VMs never hold the sign-in: each time a run's git or `gh`
needs it, they ask the daemon, which reads it from the host's `gh` as runner. Commits name the
AI member; a pull request's body ends with the person who asked for the work.

1. **Create the machine account** on GitHub, for example `<org>-bot`, with its own email
   address and two-factor authentication.
2. **Give it only what it needs.** Invite it to your organization with no base permission and
   give it **Write** on the repositories the AI members work on, and nothing more (no admin, no
   owner).
3. **Protect `main`** on each of these repositories (Settings › Branches, or a ruleset): require
   a pull request before merging. The product also stops a merge to main, a deploy and the other
   gated actions until an administrator of your team approves them; branch protection is the
   floor that holds even when that check is passed by.
4. **Sign it in on the host**, as root: `sudo -iu runner gh auth login`, choose GitHub.com and
   HTTPS, and log in with a web browser: `gh` prints a one-time code; open the address it shows
   on your own computer, signed in to GitHub as the machine account, and enter the code.
   Or use a fine-grained token: create one as the machine account (Settings › Developer settings
   › Fine-grained tokens) with your organization as resource owner, only the selected
   repositories, the permissions **Contents** and **Pull requests** set to read and write and
   nothing else (Metadata read-only comes with them), and an expiry date. Then give it to `gh`
   without showing it or writing it to a file:

   ```sh
   read -rs t && printf '%s' "$t" | sudo -iu runner gh auth login --with-token; unset t
   ```

   Do not run `gh auth setup-git`, and answer no when `gh auth login` offers to authenticate git:
   the daemon gives each VM its own credential helper. The
   sign-in stays in `~runner/.config/gh/hosts.yml` (mode 600), which no VM can see.
5. **Check**: `sudo -iu runner gh auth status` names the machine account. Within 10 minutes the
   app shows `GitHub @<login>` for this host in 设置 › 电脑, and `已登录 @<login>` in
   团队管理 › 电脑.

While the host is not signed in, a run that needs GitHub says so once in its 话题 and
administrators get an alert. When the sign-in ends (the token expired or was revoked, or
someone ran `gh auth logout`), the alert comes back; sign in again the same way.

**A team computer without VMs** (the daemon runs the CLIs straight on the computer): sign in
the system user that runs the daemon, not your own account. There the CLIs use that user's git
and `gh` as they are, so let `gh auth login` set up git as well when it asks, or give that user
an SSH key of the machine account.

**Known limit.** git needs the token to push, so a process in a run can call the credential
helper itself (`git credential fill`) and read the token while the run lasts. The `gh` in the
VM refuses `gh auth token` and `--show-token`, which blocks only the most direct way. Keep the
damage small: give the machine account as few repositories and permissions as it needs, use a
fine-grained token with an expiry date and protect `main`. Each VM, with whatever a run left in
it, is thrown away after its run.

### Check

- `systemctl --user status team-chat-daemon` is `active (running)`; the log is
  `~/.local/state/team-chat-daemon/daemon.log`.
- On the Ubuntu machine of Part 1, `bun server/scripts/admin.ts machines --env production`
  shows the host as `healthy`; in the app it is online in 设置 › 电脑.
- Let an AI member work on this host (pick the host where the app lets you choose the AI
  member's computer, or on the Ubuntu machine
  `bun server/scripts/admin.ts runner --env production --bot <member id> --runtime claude --labels vm`)
  and @ it in a topic. After its first run, check the VM network as runner:
  `python3 ~/team-chat/scripts/runner/net-check.py` (the internet works; the host, private
  ranges and other VMs do not).

### Update

- **Daemon**: it updates itself. About once an hour it asks your server for a newer release,
  downloads the Linux daemon, checks its size and SHA-256, waits until no run is active, puts
  the file in place and exits, and systemd starts the new version (`self_update = false` in
  `daemon.toml` turns this off). Your server offers a Linux daemon only for a release whose
  Linux daemon was uploaded to it; `release.sh --reupload` uploads the DMG and the Windows
  installer only. Otherwise update by hand, as runner:
  `cd ~/team-chat && git fetch --tags && git checkout v<new version> && bash scripts/runner/install-daemon.sh --version <new version>`.
  Do not stop the service: the daemon sees the new file and restarts on it once no run is
  active. A daemon built from source is updated with the build commands of step 4 again.
- **Base image**: as root, `git checkout` the new version in `/root/team-chat` and run
  `bash scripts/runner/build-base-image.sh` again. Runs that already started keep their image.
- **Host**: `unattended-upgrades` installs security updates; `host-setup.sh` may be run again
  after `git checkout` of a new version. Run it again whenever `scripts/runner/runner-vm` or
  `runner-vm.nft` changed (it reinstalls the root helper and reloads the firewall). Topics'
  working folders and repository caches are kept.
- **Caches**: as runner, `~/.local/bin/team-chat-daemon caches` lists each repository's cache
  (key, size, last used, repository); `team-chat-daemon caches clear <key>` (or `all`) removes
  one, for example after a broken toolchain or tool, and refuses a cache a run is using. The
  daemon also removes the least recently used caches by itself when `work_root` has less than
  `min_free_gb` free.
- **From a version with AI member home folders** (`/srv/runner/homes`, 1.2.7 and before): the
  daemon from 1.3.0 keeps no home folders. As root, `git checkout` the new version in
  `/root/team-chat` and run `bash scripts/runner/host-setup.sh` again, then rebuild the base
  image (it adds rustup and sccache). host-setup keeps only each member's session records
  (`.claude/projects`, `.codex/sessions`, `.pi/agent/sessions`) in `/srv/runner/homes/<id>`,
  removes the home images and `/srv/runner/home-images`, and is safe to run again. Tools
  installed in the old home folders are not moved: the daemon installs a repository's Rust
  toolchain into its cache on the first run, and AI members install other tools again as they
  need them. The daemon may update itself first: until host-setup has run, old sessions resume
  from the still mounted home images, but after a reboot they are found again only once
  host-setup has run; until then a topic that cannot resume its session gets its whole history
  as the prompt instead. Remove `homes` and `home_gb` from `[vm]` in `daemon.toml`
  (they are ignored; `team-chat-daemon doctor` notes a `home_gb` and warns while old home images
  are still on disk).
- **From a version that shared the sign-in folders with the VMs** (before home images): do the
  step above. Also remove `shares = [...]` from `[vm]` in `daemon.toml` if you added it (the
  daemon skips those folders anyway).

## Part 3. A personal high-privilege Linux host (direct host, no VMs)

If you want your AI members to work directly on your own Linux computer or dedicated cloud box with
full local tooling (Docker, Rust, Node.js, Bun, optional passwordless `sudo`) and no Firecracker
microVM layer (`runsIn: "host"`), use the direct-host setup instead of Part 2.

**Security boundary.** Without `[vm]`, runs execute straight on the host as the daemon's Linux
user, with access to everything that user can read or run (including passwordless `sudo` when
enabled). Register this host as **your own personal computer** so it only runs work you ask for.
For a shared team host where multiple people run AI members, use Part 2 (`host-setup.sh` with
Firecracker microVMs).

**Why not UID 0 (`root`).** Even in high-privilege mode, do not run the daemon or CLIs directly as
`root`: Claude Code's `--permission-mode bypassPermissions` refuses to run as UID 0, and the Linux
daemon runs as a `systemd --user` service with `loginctl enable-linger`. Creating a dedicated
non-root user (default `agent`) with `NOPASSWD:ALL` sudo and `docker` group membership gives full
system access while satisfying both requirements.

### Install

1. **Host setup**, as root on an Ubuntu 24.04 LTS machine:

   ```sh
   git clone https://github.com/Joye-Co/team-chat.git /root/team-chat
   cd /root/team-chat && git checkout v<version>      # the version of your server, or main
   bash scripts/runner/host-setup-direct.sh
   ```

   Preview first with `--dry-run`. Common flags: `--user <name>` (default `agent`), `--no-sudo`
   (skip `/etc/sudoers.d/<user>`), `--no-docker` (skip Docker), `--work-root <dir>` (default
   `/srv/runner/runs`), `--daemon-version <ver>` (default `latest`).

   It installs build and CLI tools (`build-essential`, `pkg-config`, `cmake`, `git`, `gh`, `jq`,
   `ripgrep`, `sqlite3`, `curl`, `ca-certificates`), Docker (unless `--no-docker`), Node.js 24,
   Bun, `rustup`, `sccache`, `@anthropic-ai/claude-code`, `@openai/codex`, creates the non-root
   user with `/etc/sudoers.d/<user>` (`NOPASSWD:ALL`, mode `0440`, validated with `visudo -cf`) and
   `docker` group, enables `loginctl enable-linger <user>`, installs the daemon with
   `scripts/runner/install-daemon.sh --owner <user>`, and writes a starter
   `~<user>/.config/team-chat/daemon.toml` **without `[vm]`** pointing `work_root` at
   `--work-root`.

2. **Register as a personal computer.** In the app, open **设置 › 电脑 › 添加电脑** and add this
   machine as your personal computer (我的电脑), then save the issued machine token on the host
   as the daemon user with mode `0600` (for example `~/.config/team-chat/production/machine-token`).
   Edit `~agent/.config/team-chat/daemon.toml` so `server_url` and `token_file` match your server.
   Keep `[vm]` omitted so runs execute directly on the host.

3. **Sign in to the CLIs and GitHub**, in an interactive login session as that user (`ssh agent@<host>`,
   not `su`, so `systemd --user` has a session):

   ```sh
   claude                         # sign in with your subscription
   codex login --device-auth      # if you use Codex
   gh auth login                  # allow git credential setup for direct-host pushes
   ```

4. **Check and start the service**, in the same login session as `agent`:

   ```sh
   ~/.local/bin/team-chat-daemon doctor            # exit code 0: nothing wrong
   ~/.local/bin/team-chat-daemon install-service   # systemd --user team-chat-daemon.service
   systemctl --user status team-chat-daemon
   ```

   The machine appears online in **设置 › 电脑** as your personal computer.

## What nobody has run for real yet

This guide was written from the scripts and checked without a Cloudflare account. These parts
have not been carried out end to end on a fresh Ubuntu machine and a new Cloudflare account:

- Part 1 steps 1 to 3 as written (NodeSource, the bun installer, `wrangler login --device`, the
  API token permissions, the dashboard steps for the subdomain and R2).
- `scripts/setup-server.sh` against Cloudflare: it is tested with a fake wrangler and a stub
  server (`scripts/test-setup-server.sh`), and its Worker config passes `wrangler deploy
  --dry-run`. Not run: real D1 and R2 creation, the first deploy, reading the `workers.dev`
  address from wrangler's output, `wrangler secret list` and `secret put` on a new Worker.
- Signing in with a self-hosted server in a release build of the app, 用这台电脑 against it, and
  `scripts/release.sh --reupload` from Ubuntu.
- Part 2 from a fresh host: the guest kernel, the daemon that `host-setup.sh` installs from the
  release and its self-update against a self-hosted server, the CLI sign-ins and the config
  above.
- Part 3 (`scripts/runner/host-setup-direct.sh`): syntax, option validation, and `--dry-run` plans
  are tested (`scripts/runner/host-scripts-test.sh` and `scripts/test-release-scripts.sh`), not yet
  run end to end on a fresh Ubuntu 24.04 machine.
