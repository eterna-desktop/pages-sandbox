# mkEternaPlugin (07-plugins/06-packaging, contract PLG-11): turn a plugin's source into
# $out/share/eterna/plugins/<id>/, the layout the store installs and the shell loads.
#
#   mkEternaPlugin {
#     src;                         the plugin's source (a flake's `self`)
#     manifest ? "eterna-plugin.json";
#     version ? null;              overrides the manifest's version (tests publish 0.1.0 and 0.2.0
#                                  of one tree)
#     rust ? null;                 { root ? src; cargoLock ? root + "/Cargo.lock"; package ? null;
#                                    bin ? basename of service.command; } builds the service with
#                                  Cargo and installs it at service.command
#     build ? "";                  shell commands run inside the laid-out plugin directory before it
#                                  is checked (generated QML or JavaScript, for example `tsc -p logic`)
#     nativeBuildInputs ? [ ];     tools `build` needs
#     exclude ? [ ];               paths (relative) left out of the package
#   }
#
# The manifest and every file it names are checked by `eterna-catalog check-plugin`, the same
# checker `eterna-plugin check` runs, so a package that builds loads in the shell. The output is
# named eterna-plugin-<id>-<version>; the installer finds a plugin's profile element by that name.
# Nothing here reaches the network: the build runs in Nix's sandbox like any derivation.
{ lib, stdenv, rustPlatform, jq, eterna-catalog }:

{ src
, manifest ? "eterna-plugin.json"
, version ? null
, rust ? null
, build ? ""
, nativeBuildInputs ? [ ]
, exclude ? [ ]
}:

let
  m = builtins.fromJSON (builtins.readFile "${src}/${manifest}");
  need = field: lib.assertMsg (m ? ${field}) "mkEternaPlugin: ${manifest} has no `${field}`";
  effectiveVersion = if version != null then version else m.version;
  service = m.service.command or null;
  rustRoot = if rust == null then null else rust.root or src;
  rustPart = if rust == null then null else rustPlatform.buildRustPackage ({
    pname = "eterna-plugin-${m.id}-service";
    version = effectiveVersion;
    src = rustRoot;
    cargoLock.lockFile = rust.cargoLock or "${rustRoot}/Cargo.lock";
    doCheck = false;
  } // lib.optionalAttrs (rust ? package && rust.package != null) {
    cargoBuildFlags = [ "-p" rust.package ];
  });
  bin = if rust == null then null else rust.bin or (baseNameOf service);
  # Never shipped: build inputs and local outputs.
  dropped = [ "target" "result" "flake.nix" "flake.lock" ] ++ exclude;
in
assert need "id";
assert need "version";
assert need "apiVersion";
assert lib.assertMsg (rust == null || service != null)
  "mkEternaPlugin: `rust` builds the service, so ${manifest} needs service.command";
stdenv.mkDerivation {
  pname = "eterna-plugin-${m.id}";
  version = effectiveVersion;
  name = "eterna-plugin-${m.id}-${effectiveVersion}";
  inherit src;
  nativeBuildInputs = [ jq eterna-catalog ] ++ nativeBuildInputs;
  dontConfigure = true;
  passthru = { inherit (m) id; version = effectiveVersion; service = rustPart; };

  buildPhase = ''
    runHook preBuild
    dir=$out/share/eterna/plugins/${m.id}
    mkdir -p "$dir"
    cp -r . "$dir"/
    chmod -R u+w "$dir"
    # `build` sees the whole source (it may read what `exclude` drops afterwards).
    ${lib.optionalString (build != "") ''
      (cd "$dir" && ${build})
    ''}
    ${lib.concatMapStringsSep "\n" (p: "rm -rf \"$dir\"/${lib.escapeShellArg p}") dropped}
    # Hidden top-level files and directories (notes, references, CI) are never part of a plugin.
    find "$dir" -mindepth 1 -maxdepth 1 -name '.*' -exec rm -rf {} +
    # A service binary from a local build never ships; the package builds its own.
    ${lib.optionalString (service != null && rust != null) "rm -f \"$dir\"/${lib.escapeShellArg service}"}
    ${lib.optionalString (rustPart != null) ''
      mkdir -p "$(dirname "$dir/${service}")"
      install -m755 ${rustPart}/bin/${bin} "$dir/${service}"
    ''}
    jq --arg v ${lib.escapeShellArg effectiveVersion} '.version = $v' ${lib.escapeShellArg manifest} > "$dir/eterna-plugin.json"
    ${lib.optionalString (manifest != "eterna-plugin.json") "rm -f \"$dir\"/${lib.escapeShellArg manifest}"}
    eterna-catalog check-plugin "$dir"
    runHook postBuild
  '';
  installPhase = "true";
}
