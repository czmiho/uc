# Real servers for the network tests

`../live.rs` talks to real servers and breaks them on purpose. Nothing is
installed on this computer: everything runs in Docker and listens on 127.0.0.1.

```bash
crates/uc-net/tests/servers/up.sh
crates/uc-net/tests/servers/control.py &
UC_LIVE=127.0.0.1 cargo test -p uc-net --test live
crates/uc-net/tests/servers/up.sh down
```

`control.py` breaks a server when a test asks for it, because a test may run on
another computer. From Windows in QEMU the host is 10.0.2.2:

```powershell
$env:UC_LIVE = "10.0.2.2"; cargo test -p uc-net --test live
```

One test copies from the shared directory `data` while its server is broken. It
needs to know where that is mounted: `UC_LIVE_SHARE` is `\\10.0.2.2\data` on
Windows (after `net use`), elsewhere the directory of a CIFS mount.

The active mode of FTP is tested only where the test sees the container itself.
Without `UC_LIVE` all these tests pass without doing anything.

| Container | Port | What is special |
| --- | --- | --- |
| uc-vsftpd | 2121 | FTP and explicit FTPS; wants the TLS session resumed; announces an unreachable address; no MLSD |
| uc-implicit | 2990 | the same with implicit FTPS |
| uc-proftpd | 2122 | FTP and explicit FTPS; wants the session resumed, but gives only two tickets |
| uc-pureftpd | 2123 | FTP and explicit FTPS; announces an unreachable address |
| uc-sshd | 2022, 2023 | OpenSSH, on the second port without SFTP |
| uc-dropbear | 2024 | Dropbear: no SFTP, only a shell |
| uc-samba | 445 | shares `data`, `jen čtení` and the hidden `skryty$` |
| uc-seaweedfs | 2833 | S3; empty directories really exist, but listings leave them out |
| uc-garage | 2390 | S3 in the region `garage`; says "forbidden" to a wrong key |
| uc-apache | 2080, 2443 | WebDAV at `/dav`, and at `/jinam` a redirect; 2443 has an untrusted certificate |
| uc-nextcloud | 2081 | WebDAV at `/remote.php/dav/files/joe`, uploads in parts; its first start takes a minute |

User `joe`, password `heslo`; on Nextcloud, which refuses short ones,
`Zkusebni-Heslo-123`. The key of S3 is `GK0123456789abcdef01234567`, the secret
one four times `0123456789abcdef`, the buckets are `data` and `other`. All of
this exists only in these containers.

The home directory is in memory, `full` in it has 5 MB. Nextcloud keeps the
answer about free space for five minutes, so its quota is changed only by the
test that needs it.
