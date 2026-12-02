# The NixOS module for the opt-in privileged reader.
#
# `defaultPackage` is supplied by this flake (or by a consumer's own pin), so
# the module and the binary whose lock-down it installs come from one
# revision. Everything the grant consists of — the capability, the throwaway
# user, the bounding set, the call filter — is in the unit files the package
# ships; this module only decides whether they run and who may connect.
{ defaultPackage }:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.osfacts-privileged;
in
{
  options.services.osfacts-privileged = {
    enable = lib.mkEnableOption ''
      the osfacts-privileged helper, which lets members of one group read
      other users' working directories and the owner of each listening TCP
      port. It holds CAP_SYS_PTRACE, so enabling it widens what a group member
      — and anyone who can reach a consumer such as drishti — can see about
      every process on the host'';

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      defaultText = lib.literalExpression "the osfacts package this module was imported with";
      description = ''
        The osfacts package providing `osfacts-privileged` and its systemd
        units. Pin it to the same revision as the client that connects.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "osfacts-privileged";
      description = ''
        The group whose members may connect to the helper's socket. It is
        created empty; adding users is an explicit act.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.isLinux;
        message = "services.osfacts-privileged is Linux-only.";
      }
    ];

    users.groups.${cfg.group} = { };

    # The lock-down travels with the binary: these units are the package's.
    systemd.packages = [ cfg.package ];

    systemd.sockets.osfacts-privileged = {
      wantedBy = [ "sockets.target" ];
      # A drop-in over the shipped socket unit, so the configured group is the
      # one the kernel puts on the socket file.
      socketConfig.SocketGroup = cfg.group;
    };
  };
}
