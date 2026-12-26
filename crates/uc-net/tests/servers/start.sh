#!/bin/sh
# Inside of a container: start.sh SERVER [FIRST-LAST passive port]
range=${2:-}; first=${range%-*}; last=${range#*-}
if id joe >/dev/null 2>&1; then chown joe:joe /home/joe; chmod 755 /home/joe; fi
for d in /home/joe/full; do [ -d $d ] && chown joe:joe $d; done
case $1 in
vsftpd|vsftpd-implicit)
  mkdir -p /var/run/vsftpd/empty
  cat > /etc/vsftpd.conf <<C
listen=YES
background=NO
local_enable=YES
write_enable=YES
local_umask=022
chroot_local_user=NO
pasv_min_port=$first
pasv_max_port=$last
# Nobody can reach it, like behind a badly set up NAT.
pasv_address=10.99.99.99
pasv_promiscuous=YES
port_promiscuous=YES
connect_from_port_20=NO
seccomp_sandbox=NO
rsa_cert_file=/etc/ssl/uc.crt
rsa_private_key_file=/etc/ssl/uc.key
ssl_enable=YES
force_local_logins_ssl=NO
force_local_data_ssl=NO
require_ssl_reuse=YES
ssl_ciphers=HIGH
idle_session_timeout=${IDLE:-300}
max_per_ip=${MAX:-0}
C
  [ "$1" = vsftpd-implicit ] && printf 'implicit_ssl=YES\nforce_local_logins_ssl=YES\nforce_local_data_ssl=YES\nlisten_port=990\n' >> /etc/vsftpd.conf
  exec vsftpd /etc/vsftpd.conf ;;
proftpd)
  cat > /etc/proftpd/proftpd.conf <<C
LoadModule mod_xfer.c
LoadModule mod_ls.c
LoadModule mod_site_misc.c
LoadModule mod_tls.c
ServerName uc
Port 21
User nobody
Group nogroup
UseIPv6 off
RequireValidShell off
PassivePorts $first $last
AllowOverwrite on
AllowStoreRestart on
AllowRetrieveRestart on
TLSEngine on
TLSRSACertificateFile /etc/ssl/uc.crt
TLSRSACertificateKeyFile /etc/ssl/uc.key
TLSRequired off
C
  mkdir -p /run/proftpd; exec proftpd -n -c /etc/proftpd/proftpd.conf ;;
pureftpd)
  mkdir -p /etc/ssl/private; cp /etc/ssl/uc.pem /etc/ssl/private/pure-ftpd.pem
  exec pure-ftpd -E -j -l unix -p $first:$last -P 10.99.99.99 -Y 1 -c 30 -C 30 ;;
sshd)
  mkdir -p /run/sshd /home/joe/.ssh; chown joe:joe /home/joe/.ssh; chmod 700 /home/joe/.ssh
  # The second one knows no SFTP.
  /usr/sbin/sshd -p 2023 -o Subsystem="sftp /bin/false" -o PidFile=none -o MaxStartups=100
  exec /usr/sbin/sshd -D -e -p 22 -o MaxStartups=100 ;;
dropbear)
  exec dropbear -F -E -R -p 22 ;;
samba)
  cat > /etc/samba/smb.conf <<C
[global]
server role = standalone server
map to guest = never
load printers = no
disable spoolss = yes
log level = 1
[data]
path = /home/joe
read only = no
ea support = yes
vfs objects = streams_xattr
store dos attributes = yes
[jen čtení]
path = /etc
read only = yes
[skryty\$]
path = /home/joe
C
  printf 'heslo\nheslo\n' | smbpasswd -s -a joe
  exec smbd --foreground --no-process-group --debug-stdout ;;
seaweedfs)
  cat > /etc/s3.json <<C
{"identities": [{"name": "joe", "credentials": [{"accessKey": "GK0123456789abcdef01234567",
 "secretKey": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}],
 "actions": ["Admin", "Read", "Write", "List", "Tagging"]}]}
C
  mkdir -p /home/joe/weed
  (for b in data other; do
     until echo "s3.bucket.create -name $b" | weed shell 2>&1 | grep -qE 'create bucket|exist'; do sleep 1; done
   done; touch /ready) &
  exec weed server -ip=127.0.0.1 -ip.bind=0.0.0.0 -dir=/home/joe/weed -volume.max=40 \
    -master.volumeSizeLimitMB=128 -s3 -s3.port=8333 -s3.config=/etc/s3.json ;;
garage)
  cat > /etc/garage.toml <<C
metadata_dir = "/home/joe/meta"
data_dir = "/home/joe/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "1799bccfd7411eddcf9ebd316bc1f5287ad12a68094e1c6ac6abde7e6feae1ec"
[s3_api]
s3_region = "garage"
api_bind_addr = "0.0.0.0:3900"
C
  (g() { garage "$@" 2>/dev/null; }
   until id=$(g node id -q | cut -d@ -f1) && [ -n "$id" ] && g status >/dev/null; do sleep 0.5; done
   g layout assign -z dc1 -c 1G "$id"; g layout apply --version 1
   until g key import --yes -n joe GK0123456789abcdef01234567 \
     0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef; do sleep 0.5; done
   for b in data other; do g bucket create $b; g bucket allow --read --write --owner $b --key joe; done
   touch /ready) &
  exec garage server ;;
apache)
  a2enmod -q dav dav_fs ssl auth_basic authn_file
  htpasswd -bc /etc/apache2/users joe heslo
  mkdir -p /home/joe/dav /var/lock/apache2; chown -R www-data /home/joe/dav /var/lock/apache2
  cat > /etc/apache2/sites-enabled/000-default.conf <<C
ServerName uc-apache
DavLockDB /var/lock/apache2/DavLock
Alias /dav /home/joe/dav
Alias /jinam /home/joe/dav
<Directory /home/joe/dav>
  Dav On
  AuthType Basic
  AuthName uc
  AuthUserFile /etc/apache2/users
  Require valid-user
</Directory>
<VirtualHost *:80>
</VirtualHost>
<VirtualHost *:443>
  SSLEngine on
  SSLCertificateFile /etc/ssl/uc.crt
  SSLCertificateKeyFile /etc/ssl/uc.key
</VirtualHost>
C
  touch /ready
  exec apache2ctl -D FOREGROUND ;;
nextcloud)
  export SQLITE_DATABASE=nextcloud NEXTCLOUD_ADMIN_USER=joe NEXTCLOUD_ADMIN_PASSWORD=Zkusebni-Heslo-123 \
    NEXTCLOUD_TRUSTED_DOMAINS="127.0.0.1 localhost 10.0.2.2 uc-nextcloud"
  occ() { su -s /bin/sh www-data -c "php /var/www/html/occ $*"; }
  (until occ status 2>/dev/null | grep -q 'installed: true'; do sleep 1; done
   occ config:system:set auth.bruteforce.protection.enabled --type=boolean --value=false
   occ config:system:set ratelimit.protection.enabled --type=boolean --value=false
   touch /ready) &
  exec /entrypoint.sh apache2-foreground ;;
esac
