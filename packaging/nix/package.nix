{
  lib,
  stdenv,
  rustPlatform,
  fetchFromGitHub,
  noto-fonts-color-emoji,
  vulkan-loader,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "akort-design";
  version = "1.0.0";

  src = fetchFromGitHub {
    owner = "akort-org";
    repo = "akort-design";
    tag = "v${finalAttrs.version}";
    hash = "sha256-M7jrQhouPw+y+Qu+ntczhF0Yy4udJgix6MTMQV+znZs=";
  };

  cargoHash = "sha256-D3v63HODm8vC7uvn6Rbk615YFxwrFGkbKvdjcTSkac4=";

  nativeCheckInputs = [ noto-fonts-color-emoji ];

  cargoBuildFlags = [
    "--bin"
    "akort-design"
  ];
  cargoTestFlags = [ "--lib" ];

  preCheck = ''
    export OPENPENCIL_FONT_DIRS="$PWD/assets/fonts:${noto-fonts-color-emoji}/share/fonts"
  '';

  postInstall = ''
    install -Dm644 LICENSE THIRD_PARTY_NOTICES.md -t "$out/share/licenses/${finalAttrs.pname}"
    install -Dm644 assets/fonts/OFL-Inter.txt assets/fonts/OFL-JetBrainsMono.txt assets/icons/Lucide-LICENSE.txt \
      -t "$out/share/licenses/${finalAttrs.pname}/licenses"
  '';

  postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
    patchelf --add-rpath "${lib.makeLibraryPath [ vulkan-loader ]}" "$out/bin/akort-design"
  '';

  meta = {
    description = "Standalone pure-Rust headless UI design engine, compiler, linter, VCS toolkit, and read-only Figma MCP server";
    homepage = "https://github.com/akort-org/akort-design";
    changelog = "https://github.com/akort-org/akort-design/releases/tag/v${finalAttrs.version}";
    license = with lib.licenses; [
      mit
      ofl
      isc
    ];
    mainProgram = "akort-design";
    platforms = lib.platforms.unix;
  };
})
