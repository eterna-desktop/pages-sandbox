{
  description = "@NAME@, an Eterna plugin";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";
    # The plugin SDK (mkEternaPlugin and the manifest checker). Locally, `eterna-plugin build`
    # points this at the SDK of the installed Eterna; the dev catalog points it at its own copy.
    eterna-sdk = {
      url = "github:eterna-desktop/eterna?dir=crates/eterna-catalog";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, eterna-sdk }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      mkEternaPlugin = eterna-sdk.lib.mkEternaPlugin pkgs;
    in
    {
      packages.${system}.default = mkEternaPlugin {
        src = self;
        # The service named by service.command, built from Cargo.toml with Cargo.lock.
        rust = { };
      };
      devShells.${system}.default = pkgs.mkShell { packages = [ pkgs.cargo pkgs.rustc ]; };
    };
}
