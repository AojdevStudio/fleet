# Import this module from /etc/nixos/configuration.nix before fleet apply.
# Runner names, paths, labels and registration remain owned by fleet.toml.
{ pkgs, ... }: {
  programs.nix-ld.enable = true;
  programs.nix-ld.libraries = with pkgs; [
    stdenv.cc.cc zlib openssl icu krb5 lttng-ust curl libunwind
  ];
  # The upstream runner's service and auto-update scripts use /bin/bash, and
  # worker mutations serialize on a host-wide lock file under /run/lock.
  systemd.tmpfiles.rules = [
    "L /bin/bash - - - - /run/current-system/sw/bin/bash"
    "f /run/lock/runner-fleet-mutation.lock 0644 root root -"
  ];
  environment.systemPackages = with pkgs; [
    bash coreutils curl gnutar gzip git glibc.bin
  ];
}
