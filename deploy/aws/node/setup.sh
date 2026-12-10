#!/bin/bash
# Bakes a Quark node image on Amazon Linux 2023 (arm64). Run as root on a
# builder instance by deploy/aws/scripts/node-image.sh, which passes the
# quark-relay download URL as $1. The instance powers off when done.
set -euo pipefail
relay_url="$1"

dnf install -y -q git tmux jq tar gzip nodejs npm
dnf install -y -q bubblewrap || echo "bubblewrap is not packaged here; workers run without it"

# GitHub's CLI from its own package repository.
cat > /etc/yum.repos.d/gh-cli.repo <<'REPO'
[gh-cli]
name=GitHub CLI
baseurl=https://cli.github.com/packages/rpm
enabled=1
gpgcheck=1
gpgkey=https://cli.github.com/packages/githubcli-archive-keyring.gpg
REPO
dnf install -y -q gh

# Harness CLIs; a node with none of them can still run the others.
npm install -g --silent @anthropic-ai/claude-code || echo "Claude Code not installed"
npm install -g --silent @openai/codex || echo "Codex not installed"

# Workers and the relay run as quark; its home holds their clones.
id quark >/dev/null 2>&1 || useradd --create-home --home-dir /home/quark quark
install -d -o quark -g quark -m 0700 /var/lib/quark

curl -fsSL -o /usr/local/bin/quark-relay.new "$relay_url"
chmod 0755 /usr/local/bin/quark-relay.new
/usr/local/bin/quark-relay.new version
mv -f /usr/local/bin/quark-relay.new /usr/local/bin/quark-relay

install -m 0644 /tmp/quark-relay-dial.service /etc/systemd/system/quark-relay-dial.service
systemctl enable quark-relay-dial.service

# New instances start clean: their own host keys, cloud-init run, no token.
rm -f /var/lib/quark/node-token
cloud-init clean --logs
rm -f /etc/ssh/ssh_host_*
