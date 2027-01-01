{
  description = "Slipway — a Linux tray and desktop app for a Tailscale tailnet";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    fenix = {
      url = "github:figsoda/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, crane, fenix }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};

      # gpui-kit 1.1 requires Rust 1.100+, which nixpkgs' rustc trails, so
      # the toolchain (rustc, cargo, rustfmt, clippy) comes from fenix's
      # stable channel, pinned by flake.lock. Crane builds with the same
      # toolchain so the checks and the package share one set of cached
      # dependency builds.
      toolchain = fenix.packages.${system}.stable.toolchain;
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

      # Native libraries the GPUI stack links against on Linux. D-Bus needs
      # nothing here: ksni and zbus are pure Rust.
      graphicsLibs = with pkgs; [
        fontconfig
        freetype
        libxkbcommon
        vulkan-loader
        wayland
        libxcb
      ];

      # A Nix-built Vulkan app cannot load a non-NixOS host's drivers (their
      # libdrm and libLLVM are not in the Nix environment), so the loader is
      # pointed at the flake's own Mesa. Anything the user set themselves
      # wins, and on NixOS the system driver under /run/opengl-driver keeps
      # precedence. The loader also accepts a directory in these variables,
      # so the ICD JSONs need no enumerating. The host's implicit MESA
      # device-select layer fails to load outside a dev shell and is useless
      # once the loader uses our Mesa; silence it unless the user configured
      # layers themselves.
      vulkanDriverSetup = pkgs.writeText "slipway-vulkan-setup" ''
        if [ -z "''${VK_DRIVER_FILES-}''${VK_ICD_FILENAMES-}" ] && [ ! -d /run/opengl-driver ]; then
          export VK_DRIVER_FILES="${pkgs.mesa}/share/vulkan/icd.d"
          export VK_ICD_FILENAMES="${pkgs.mesa}/share/vulkan/icd.d"
        fi
        export VK_LOADER_LAYERS_DISABLE="''${VK_LOADER_LAYERS_DISABLE-VK_LAYER_MESA_device_select}"
      '';

      fonts = pkgs.lib.makeSearchPath "share/fonts/truetype" [
        pkgs.plus-jakarta-sans
        pkgs.jetbrains-mono
      ];

      commonArgs = {
        pname = "slipway";
        src = pkgs.lib.cleanSourceWith {
          src = self;
          filter = path: type:
            craneLib.filterCargoSources path type || pkgs.lib.hasSuffix "/assets/slipway.svg" path;
        };
        buildInputs = graphicsLibs;
        nativeBuildInputs = [ pkgs.pkg-config ];
        # Test binaries link the GUI stack, so they need the same libraries
        # at runtime as the app does.
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphicsLibs;
      };

      # Dependency builds once, shared by the clippy and test checks and
      # the package.
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;

      slipway = craneLib.buildPackage (commonArgs // {
        inherit cargoArtifacts;
        # The tests run as their own flake check; keep the package build lean.
        doCheck = false;
        nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.makeWrapper ];
        postInstall = ''
          install -Dm644 assets/slipway.svg $out/share/icons/hicolor/scalable/apps/slipway.svg
          install -Dm644 ${./assets/slipway.desktop} $out/share/applications/slipway.desktop
          mkdir -p $out/libexec
          mv $out/bin/slipway $out/libexec/slipway
          # The unwrapped binary stays in libexec; this wrapper gives it the
          # runtime libraries and Vulkan drivers without a dev shell.
          makeWrapper $out/libexec/slipway $out/bin/slipway \
            --set SLIPWAY_FONTS "${fonts}" \
            --run "source ${vulkanDriverSetup}" \
            --suffix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath graphicsLibs}
        '';
        meta = {
          mainProgram = "slipway";
          license = pkgs.lib.licenses.agpl3Only;
          platforms = [ system ];
        };
      });
    in
    {
      packages.${system} = {
        inherit slipway;
        default = slipway;
      };

      # `nix run . -- --minimized` starts Slipway; arguments pass through.
      apps.${system}.default = {
        type = "app";
        program = "${slipway}/bin/slipway";
        meta = {
          inherit (slipway.meta) mainProgram;
          description = "Linux tray and desktop app for a Tailscale tailnet";
        };
      };

      # `nix flake check` runs everything here: formatting, Clippy, the
      # workspace tests (mock sockets only — the Nix sandbox has no
      # tailscaled and no network), and the package build.
      checks.${system} = {
        fmt = craneLib.cargoFmt commonArgs;
        clippy = craneLib.cargoClippy (commonArgs // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
        });
        test = craneLib.cargoTest (commonArgs // {
          inherit cargoArtifacts;
          cargoTestExtraArgs = "--workspace";
        });
        package = slipway;
      };

      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = [
          toolchain
          pkgs.pkg-config
        ];
        buildInputs = graphicsLibs;
        # `cargo run` inside the shell must find libvulkan, libxkbcommon,
        # libwayland, and fontconfig at runtime, and the same Vulkan
        # drivers the wrapped package uses.
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphicsLibs;
        SLIPWAY_FONTS = fonts;
        shellHook = ''
          source ${vulkanDriverSetup}
        '';
      };

      # Re-export the flake's own package so consumers on stable nixpkgs still
      # get Slipway's pinned fenix toolchain and Mesa unless they set
      # `inputs.nixpkgs.follows`.
      overlays.default = _final: prev: {
        slipway = self.packages.${prev.stdenv.hostPlatform.system}.slipway;
      };

      homeManagerModules.default = import ./nix/home-manager.nix self;
    };
}
