{
  inputs = {
    naersk.url = "github:nix-community/naersk/master";
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    pre-commit-hooks = {
      url = "github:cachix/git-hooks.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    training-wheels = {
      url = "git+https://tangled.org/ngp.computer/training-wheels?ref=master";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.git-hooks.follows = "pre-commit-hooks";
    };
    utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      pre-commit-hooks,
      training-wheels,
      utils,
      naersk,
    }:
    let
      homeManagerModules = rec {
        tsk = import ./nix/home-manager/tsk.nix { inherit self; };
        default = tsk;
      };
    in
    utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        naersk-lib = pkgs.callPackage naersk { };
        tsk = naersk-lib.buildPackage ./.;
        pre-commit-check = pre-commit-hooks.lib.${system}.run {
          src = ./.;
          imports = [ training-wheels.preCommitModules.default ];
          hooks = {
            clippy.enable = true;
            nixfmt.enable = true;
            rustfmt.enable = true;
          };
        };
      in
      {
        packages.default = tsk;
        defaultPackage = tsk;
        devShell =
          with pkgs;
          mkShell {
            buildInputs = [
              libiconv
              cargo
              rustc
              rustfmt
              rust-analyzer
              rustPackages.clippy
              plan9port
              pandoc
            ]
            ++ pre-commit-check.enabledPackages;
            inherit (pre-commit-check) shellHook;
            RUST_SRC_PATH = rustPlatform.rustLibSrc;
          };
      }
    )
    // {
      inherit homeManagerModules;
      nixosModules.default = import ./module.nix { inherit self; };
      nixosModules.tsk-serv = self.nixosModules.default;
    };
}
