# The web frontend: TypeScript, React, Tailwind, Vite.  Dependencies come
# from web/pnpm-lock.yaml.  The Connect client code generated from proto/
# is committed under web/src/gen, so nothing is generated or fetched during
# the build.  Output: the Vite `dist/` directory, or with `compact`, the
# build without fonts or the desk phone's pages (`pnpm build:compact`),
# which firmware embeds.
{
  lib,
  stdenv,
  nodejs,
  pnpm,
  pnpmConfigHook,
  fetchPnpmDeps,
  pnpmDepsHash,
  compact ? false,
}:
let
  root = ../.;
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (lib.fileset.fileFilter (f: f.name != "node_modules" && f.name != "dist" && f.name != "dist-compact") (root + "/web"))
      # The VVX's front panels, which the Screen page draws.
      (root + "/assets/vvx-front-panels.json")
      (root + "/assets/yealink-front-panels.json")
    ];
  };
in
stdenv.mkDerivation (finalAttrs: {
  pname = "opendeskphone-web-frontend${lib.optionalString compact "-compact"}";
  version = "3.4.4";
  inherit src;
  sourceRoot = "source/web";
  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
  ];
  pnpmDeps = fetchPnpmDeps {
    # Named alike in both builds, so that they share the store.
    pname = "opendeskphone-web-frontend";
    inherit (finalAttrs)
      version
      src
      sourceRoot
      ;
    fetcherVersion = 5;
    hash = pnpmDepsHash;
  };
  buildPhase = ''
    runHook preBuild
    pnpm run ${if compact then "build:compact" else "build"}
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    cp -r ${if compact then "dist-compact" else "dist"} $out
    runHook postInstall
  '';
})
