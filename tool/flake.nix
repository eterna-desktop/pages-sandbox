{
  description = "eterna-catalog, the publishing tool the workflows run (a snapshot of Eterna's crates/eterna-catalog)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
    in
    {
      packages.${system}.default = pkgs.callPackage ./eterna-catalog/package.nix { sdk = ./eterna-catalog; };
    };
}
