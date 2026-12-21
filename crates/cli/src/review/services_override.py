# Runs in the review VM. Writes a Compose override that puts every service
# of the project on the VM's own network (the VM has no bridge or firewall),
# builds images on that network too, and maps the services' names to
# 127.0.0.1 in /etc/hosts. Prints the override's path.
#   python3 -I -c "$SCRIPT" compose.yaml
import json
import subprocess
import sys

compose = sys.argv[1]
config = subprocess.run(
    ["docker", "compose", "-f", compose, "config", "--format", "json"],
    capture_output=True,
    text=True,
)
if config.returncode != 0:
    sys.stderr.write(config.stderr)
    sys.exit(f"Compose could not read {compose}: see its message above")
project = json.loads(config.stdout)
names, lines = set(), ["services:"]
for name, service in sorted(project.get("services", {}).items()):
    names.add(name)
    for key in ("hostname", "container_name"):
        if service.get(key):
            names.add(service[key])
    for network in (service.get("networks") or {}).values():
        names.update((network or {}).get("aliases") or [])
    lines += [
        f"  {json.dumps(name)}:",
        "    network_mode: host",
        "    networks: !reset null",
        "    ports: !reset []",
        "    links: !reset []",
        # Some Docker versions refuse a host name on the host's network; the
        # name still resolves through /etc/hosts.
        "    hostname: !reset null",
        "    domainname: !reset null",
    ]
    if service.get("build"):
        lines += ["    build:", "      network: host"]
out = "/tmp/habitat-services.override.yaml"
with open(out, "w") as file:
    file.write("\n".join(lines) + "\n")
with open("/etc/hosts") as file:
    known = file.read().split()
new = sorted(n for n in names if n not in known)
if new:
    with open("/etc/hosts", "a") as file:
        file.write("127.0.0.1 " + " ".join(new) + "\n")
print(out)
