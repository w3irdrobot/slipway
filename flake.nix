{
  description = "Slipway — a Linux tray and desktop app for a Tailscale tailnet";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    fenix = {
      url = "github:figsoda/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, fenix }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      # gpui-kit 1.1 requires Rust 1.100+, which nixpkgs' rustc trails, so
      # the toolchain (rustc, cargo, rustfmt, clippy) comes from fenix's
      # stable channel, pinned by flake.lock.
      toolchain = fenix.packages.${system}.stable.toolchain;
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
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = [
          toolchain
          pkgs.pkg-config
        ];
        buildInputs = graphicsLibs;
        # `cargo run` inside the shell must find libvulkan, libxkbcommon,
        # libwayland, and fontconfig at runtime.
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphicsLibs;
      };
    };
}
