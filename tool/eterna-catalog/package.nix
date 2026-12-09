# eterna-catalog, eterna-store and eterna-plugin. Used by Eterna's flake, by this directory's own
# flake (the plugin SDK) and by scripts/shell-dev.nix.
#
# `sdk` is the SDK flake source this build came from; `eterna-plugin build` uses it as the
# default `eterna-sdk` input, so a plugin builds against the SDK of the Eterna it runs on.
{ lib, rustPlatform, sdk ? null }:

rustPlatform.buildRustPackage {
  pname = "eterna-catalog";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./templates
      (lib.fileset.maybeMissing ./tests)
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  doCheck = false; # `cargo test` is the unit-test run (the eterna-catalog-tests check)
  env = lib.optionalAttrs (sdk != null) { ETERNA_SDK = "${sdk}"; };
  meta.mainProgram = "eterna-catalog";
}
