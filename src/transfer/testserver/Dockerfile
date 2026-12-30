# Testserver für den Dateitransfer: SFTP, FTP, FTPES, FTPS, WebDAV, WebDAVS. Nur für 127.0.0.1.
# docker build -t rdpm-transfer-test src/transfer/testserver
# docker run -d --rm --name rdpm-transfer-test -p 127.0.0.1:42021-42022:42021-42022 -p 127.0.0.1:42080:42080 -p 127.0.0.1:42443:42443 -p 127.0.0.1:42990:42990 -p 127.0.0.1:42100-42139:42100-42139 rdpm-transfer-test
# REMOTEJECT_TRANSFER_LIVE=1 cargo test --bin Remoteject transfer_live -- --ignored
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends openssh-server vsftpd apache2 openssl && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash -G www-data test && echo 'test:nur-ein-Test-1' | chpasswd \
 && mkdir -m 700 /home/test/.ssh && echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF9o+t62SOHwLGHPQlh2SGRgm0En+AA5Z7zfUvCYCyp2 wegwerf' > /home/test/.ssh/authorized_keys && chown -R test:test /home/test/.ssh \
 && mkdir -p /run/sshd /var/run/vsftpd/empty /srv/dav && chown www-data:www-data /srv/dav \
 && openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj /CN=transfer-test -keyout /etc/ssl/test.key -out /etc/ssl/test.crt
RUN printf '%s\n' 'listen=YES' 'background=NO' 'local_enable=YES' 'write_enable=YES' 'local_umask=022' 'anonymous_enable=NO' \
 'pasv_enable=YES' 'pasv_address=127.0.0.1' 'seccomp_sandbox=NO' 'utf8_filesystem=YES' 'pam_service_name=vsftpd' 'secure_chroot_dir=/var/run/vsftpd/empty' \
 'ssl_enable=YES' 'rsa_cert_file=/etc/ssl/test.crt' 'rsa_private_key_file=/etc/ssl/test.key' 'force_local_data_ssl=NO' 'force_local_logins_ssl=NO' 'require_ssl_reuse=YES' 'ssl_ciphers=HIGH' > /etc/vsftpd.base \
 && (cat /etc/vsftpd.base; echo listen_port=42021; echo pasv_min_port=42100; echo pasv_max_port=42119) > /etc/vsftpd-a.conf \
 && (cat /etc/vsftpd.base; echo listen_port=42990; echo implicit_ssl=YES; echo pasv_min_port=42120; echo pasv_max_port=42139) > /etc/vsftpd-b.conf
RUN a2enmod dav dav_fs ssl auth_basic >/dev/null && htpasswd -bc /etc/apache2/dav.pw test nur-ein-Test-1 \
 && printf '%s\n' 'Listen 42080' 'Listen 42443' 'DavLockDB /var/lock/apache2/DavLock' 'ServerName localhost' \
 'Alias /dav /srv/dav' '<Directory /srv/dav>' 'Dav On' 'AuthType Basic' 'AuthName dav' 'AuthUserFile /etc/apache2/dav.pw' 'Require valid-user' '</Directory>' \
 '<VirtualHost *:42443>' 'SSLEngine on' 'SSLCertificateFile /etc/ssl/test.crt' 'SSLCertificateKeyFile /etc/ssl/test.key' '</VirtualHost>' > /etc/apache2/conf-enabled/dav.conf
CMD ["bash","-c","/usr/sbin/sshd -p 42022; vsftpd /etc/vsftpd-a.conf & vsftpd /etc/vsftpd-b.conf & exec apachectl -D FOREGROUND"]
