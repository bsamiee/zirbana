mkdir -p -m 700 /root/.ssh
echo "$1" > /root/.ssh/authorized_keys
exec /usr/sbin/sshd -i -o PermitRootLogin=yes -o AllowTcpForwarding=remote -o GatewayPorts=yes
