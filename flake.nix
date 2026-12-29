{
  description = "rfiles native Wayland file manager, quick previewer, and 1:1 file picker powered by GPUI and Meniscus";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/23bf3288d87fd6d46b0f2ef6e7050b770839f5d6";

  outputs =
    { self, nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      inherit (pkgs) lib;
      libraries = with pkgs; [
        fontconfig
        freetype
        libdrm
        libgcc
        libglvnd
        libx11
        libxcb
        libxkbcommon
        mesa
        openssl
        vulkan-loader
        wayland
      ];
      tools = with pkgs; [
        clang
        pkg-config
      ];
      fonts = pkgs.makeFontsConf {
        fontDirectories = with pkgs; [
          cantarell-fonts
          dejavu_fonts
          noto-fonts-cjk-sans
          noto-fonts-color-emoji
        ];
      };
      manifest = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      rfiles = pkgs.rustPlatform.buildRustPackage {
        pname = "rfiles";
        version = manifest.package.version;
        src = lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [
            ./Cargo.toml
            ./Cargo.lock
            ./src
          ];
        };
        strictDeps = true;
        cargoLock = {
          lockFile = ./Cargo.lock;
          outputHashes = {
            "gpui-0.3.0" = "sha256-puTko3x55MHIAKZALLJg9pU9ZsgrQtlY+KjAah5TsUw=";
            "meniscus-core-0.3.0" = "sha256-RfAJbcS8RTbRaXkz/qWCsNDkz1ESigMcymwN/4HLQ14=";
            "wgpu-31.0.1" = "sha256-HRs6Dox2zZZ60++39Jh/uQ/QnpaforxqbCOHxdyVrX4=";
            "zed-font-kit-0.14.1-zed" = "sha256-KXygi0olNQi5yM8eaJVykNDtbPMDjT+cWPBF8UrtXR4=";
            "wasm_thread-0.3.3" = "sha256-+lRLCIk0S6Y5ORYjDKsYYHia2FtoSoh+rWkQh7mnPBE=";
          };
        };
        nativeBuildInputs = tools ++ [
          pkgs.autoPatchelfHook
          pkgs.makeWrapper
        ];
        buildInputs = libraries;
        runtimeDependencies = map lib.getLib libraries;
        preCheck = ''
          export HOME="$TMPDIR/home"
          mkdir -p "$HOME"
          export FONTCONFIG_FILE=${fonts}
          unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY HYPRLAND_INSTANCE_SIGNATURE DBUS_SESSION_BUS_ADDRESS
        '';
        postInstall = ''
          mkdir -p "$out/share/applications"
          cat > "$out/share/applications/rfiles.desktop" <<EOF
          [Desktop Entry]
          Type=Application
          Name=rfiles
          GenericName=File Manager
          Exec=$out/bin/rfiles %U
          Icon=system-file-manager
          Categories=System;FileManager;
          MimeType=inode/directory;
          Terminal=false
          EOF
          wrapProgram "$out/bin/rfiles" \
            --prefix LD_LIBRARY_PATH : "${
              lib.makeLibraryPath [
                pkgs.libglvnd
                pkgs.mesa
                pkgs.vulkan-loader
              ]
            }" \
            --run 'if [[ -z "$FONTCONFIG_FILE" && ! -r /etc/fonts/fonts.conf ]]; then export FONTCONFIG_FILE=${fonts}; fi'
        '';
        meta = {
          description = "Native Wayland file manager, quick previewer, and file picker powered by GPUI and Meniscus";
          mainProgram = "rfiles";
        };
      };
    in
    {
      packages.${system}.default = rfiles;
      overlays.default = final: _prev: { rfiles = self.packages.${system}.default; };
      apps.${system}.default = {
        type = "app";
        program = lib.getExe rfiles;
        meta.description = "Native Wayland file manager and file picker";
      };

      devShells.${system}.default = pkgs.mkShell {
        strictDeps = true;
        packages =
          tools
          ++ (with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            git
            mold
            sccache
            fontconfig.bin
            dbus
            libnotify
          ]);
        buildInputs = libraries;
        LD_LIBRARY_PATH = lib.makeLibraryPath libraries;
        FONTCONFIG_FILE = fonts;
        RUSTC_WRAPPER = "sccache";
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
        shellHook = ''
          export SCCACHE_DIR="''${XDG_CACHE_HOME:-$HOME/.cache}/sccache"
        '';
      };

      checks.${system}.formatting =
        pkgs.runCommand "rfiles-format"
          {
            nativeBuildInputs = with pkgs; [
              cargo
              rustfmt
            ];
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./src
              ];
            };
          }
          ''
            cd "$src"
            cargo fmt --all -- --check
            touch "$out"
          '';
    };
}
