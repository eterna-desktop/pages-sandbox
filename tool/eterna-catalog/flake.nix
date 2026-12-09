{
  # The Eterna plugin SDK. A plugin's flake takes this as its `eterna-sdk` input:
  #
  #   inputs.eterna-sdk.url = "github:eterna-desktop/eterna?dir=crates/eterna-catalog";
  #   packages.x86_64-linux.default = eterna-sdk.lib.mkEternaPlugin pkgs { src = self; };
  #
  # It is self-contained (only nixpkgs), so the dev catalog can point plugins at its own synced
  # copy (`channels/<name>.toml` [inputs]) and `eterna-plugin build` at the installed one.
  description = "Eterna plugin SDK: mkEternaPlugin, the manifest checker and the store tools";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      toolFor = pkgs: pkgs.callPackage ./package.nix { sdk = self; };
    in
    {
      # mkEternaPlugin pkgs { src, manifest?, version?, rust?, build?, nativeBuildInputs? }
      lib.mkEternaPlugin = pkgs: pkgs.callPackage ./nix/mkEternaPlugin.nix { eterna-catalog = toolFor pkgs; };

      packages.${system} = rec {
        eterna-catalog = toolFor nixpkgs.legacyPackages.${system};
        default = eterna-catalog;
      };
    };
}
