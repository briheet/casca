# Codex CLI, pinned: the official release binary from GitHub. nixpkgs has a
# different version (0.180.0 at the locked revision); 0.177.3 is the version
# tested together with nono 0.84.0 and Claude Code 2.1.351.
# The Linux binaries are static (musl) and need no patching. They are listed
# from the official artifacts but have not been run by this project.
{
  lib,
  stdenvNoCC,
  fetchurl,
}:
let
  version = "0.177.3";
  artifacts = {
    aarch64-darwin = {
      triple = "aarch64-apple-darwin";
      hash = "sha256-9rCqmlR6PlHBYBA+e8ddUHCELomG2bE0tS0l7ktwujQ=";
    };
    x86_64-linux = {
      triple = "x86_64-unknown-linux-musl";
      hash = "sha256-vZg/KgUlzvc2KH6G7Mx0G1GGclLuqJHswpZ61sg+GRo=";
    };
    aarch64-linux = {
      triple = "aarch64-unknown-linux-musl";
      hash = "sha256-iNtZaVyM+WN66ayZeOA32WnRHB2GL34mhHr0SAN0YIA=";
    };
  };
  artifact = artifacts.${stdenvNoCC.hostPlatform.system};
in
stdenvNoCC.mkDerivation {
  pname = "codex";
  inherit version;

  src = fetchurl {
    url = "https://github.com/openai/codex/releases/download/rust-v${version}/codex-${artifact.triple}.tar.gz";
    inherit (artifact) hash;
  };

  sourceRoot = ".";
  dontBuild = true;
  # The release binary is used as published.
  dontStrip = true;
  dontFixup = true;

  installPhase = ''
    install -Dm755 codex-${artifact.triple} $out/bin/codex
  '';

  meta = {
    description = "OpenAI Codex CLI (official release binary)";
    homepage = "https://github.com/openai/codex";
    license = lib.licenses.asl20;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    platforms = builtins.attrNames artifacts;
    mainProgram = "codex";
  };
}
