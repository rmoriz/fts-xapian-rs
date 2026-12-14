# contrib

Example files for Debian (Dovecot 2.4 + systemd).

- `dovecot/90-fts-xapian-rs.conf` — config drop-in for
  `/etc/dovecot/conf.d/`: enables `fts` and `fts_xapian_rs`, sets the driver,
  adds the mandatory `language` block and the backend settings.
- `systemd/fts-xapian-rs-optimize.service` + `.timer` — runs
  `doveadm fts optimize -A` daily (drains the expunge queue, keeps the index
  compact).

## Installation

```sh
sudo apt install ./fts-xapian-rs_<version>_amd64.deb

# Config drop-in: adjust `mail_plugins` if you use other mail plugins
# (Dovecot 2.4 has no `$mail_plugins` variable; list all plugins there).
sudo install -m 0644 contrib/dovecot/90-fts-xapian-rs.conf /etc/dovecot/conf.d/
sudo doveconf -n >/dev/null && sudo systemctl reload dovecot

# Initial indexing (or let fts_autoindex do it)
sudo doveadm index -A

# Daily maintenance timer
sudo install -m 0644 contrib/systemd/fts-xapian-rs-optimize.service \
    contrib/systemd/fts-xapian-rs-optimize.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now fts-xapian-rs-optimize.timer
```

Remove (or keep) the `language en { default = yes }` block in the drop-in:
only one language may be `default` and this backend ignores the language
entirely (see README, "The mandatory `language` block").
