{
  description = "eterna-catalog, the publishing tool the workflows run";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
    in
    {
      packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
        pname = "eterna-catalog";
        version = "0.1.0";
        src = ./eterna-catalog;
        cargoLock.lockFile = ./eterna-catalog/Cargo.lock;
        doCheck = false;
        meta.mainProgram = "eterna-catalog";
      };
    };
}
