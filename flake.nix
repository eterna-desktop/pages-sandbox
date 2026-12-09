{
  description = "Dummy plugin for the sandbox publish pipeline";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      m = builtins.fromJSON (builtins.readFile ./eterna-plugin.json);
      src = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.unions [ ./eterna-plugin.json ./qml ];
      };
    in
    {
      packages.${system}.default = pkgs.runCommand "eterna-plugin-${m.id}-${m.version}" { nativeBuildInputs = [ pkgs.jq ]; } ''
        dir=$out/share/eterna/plugins/${m.id}
        mkdir -p "$dir"
        cp -r ${src}/. "$dir"/
        jq -e '(.id | type == "string") and (.version | type == "string") and (.apiVersion | type == "number")' "$dir/eterna-plugin.json" > /dev/null
      '';
    };
}
