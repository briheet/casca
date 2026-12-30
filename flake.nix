{
  description = "Casca: every tool the project is built, checked and run with";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # Builds the exact toolchain named in rust-toolchain.toml.
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-linux"
        "aarch64-linux"
      ];
      forEachSystem =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
              # Claude Code is the only unfree package allowed.
              config.allowUnfreePredicate = pkg: nixpkgs.lib.getName pkg == "claude-code";
            }
          )
        );
    in
    {
      devShells = forEachSystem (pkgs: {
        # mkShell supplies the C compiler and linker that the bundled SQLite
        # (rusqlite) and blake3 are built with.
        default = pkgs.mkShell {
          packages = [
            # rustc, cargo, rustfmt, clippy, rust-src, rust-analyzer
            (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
            pkgs.just # the command runner (justfile)
            pkgs.cargo-deny # `just deny` (DEP-3)
            pkgs.ripgrep # `just scan` (the reviewer's rg commands)

            # The apps the plugin tests run for real, pinned here so the tests
            # do not depend on what the person has installed.
            pkgs.tmux # plugins/tmux tests, `just chain`
            pkgs.nushell # plugins/shell tests, `just chain`

            # The agent tools casca will launch, pinned to the versions tested
            # together. Not used by the build.
            pkgs.nono # sandbox; nixpkgs has the tested 0.84.0
            # nixpkgs' package, with the official manifest of 2.1.351
            (pkgs.claude-code.override {
              manifest = pkgs.lib.importJSON ./nix/claude-code-manifest.json;
            })
            (pkgs.callPackage ./nix/codex.nix { }) # 0.177.3, official binary
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.libiconv ];

          # The justfile refuses to run without this.
          CASCA_DEV_SHELL = "1";
        };
      });
    };
}
