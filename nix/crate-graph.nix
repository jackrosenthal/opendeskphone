# The crate graph's boundaries, read from the lock files:
# - No shared crate (opendeskphone-*) depends on an odp-smol crate, except
#   odp-smol-image, the image format that the image tool packages.
# - odp-smol's application links one SIP user agent: one crate built on
#   rsipstack, opendeskphone-sip.
# The lock files list the dependencies of every feature of the root
# workspace's members, and of the features the boards turn on.
{ lib, runCommand }:
let
  root = ../.;

  # Each package of a lock file by "name version", with its dependencies
  # by the same key.
  graph =
    lockFile:
    let
      packages = (lib.importTOML lockFile).package;
      byName = lib.groupBy (p: p.name) packages;
      key = p: "${p.name} ${p.version}";
      # A dependency is "name", "name version", or "name version (source)".
      resolve =
        d:
        let
          parts = lib.splitString " " d;
        in
        if lib.length parts == 1 then
          key (lib.head byName.${d})
        else
          "${lib.elemAt parts 0} ${lib.elemAt parts 1}";
    in
    lib.listToAttrs (
      map (
        p:
        lib.nameValuePair (key p) {
          inherit (p) name;
          deps = map resolve (p.dependencies or [ ]);
        }
      ) packages
    );

  # The packages `start` depends on, itself included.
  closure =
    g: start:
    map (x: g.${x.key}) (
      lib.genericClosure {
        startSet = [ { key = start; } ];
        operator = x: map (key: { inherit key; }) g.${x.key}.deps;
      }
    );

  keysNamed = g: name: lib.filter (k: g.${k}.name == name) (lib.attrNames g);

  rootGraph = graph (root + "/Cargo.lock");
  shared = lib.filter (k: lib.hasPrefix "opendeskphone-" rootGraph.${k}.name) (
    lib.attrNames rootGraph
  );
  smolDeps =
    k:
    lib.filter (n: lib.hasPrefix "odp-smol-" n && n != "odp-smol-image") (
      lib.unique (map (p: p.name) (closure rootGraph k))
    );
  sharedErrors = lib.concatMap (
    k:
    map (n: "${rootGraph.${k}.name} depends on ${n}, an odp-smol crate") (smolDeps k)
  ) shared;

  smolGraph = graph (root + "/smol/Cargo.lock");
  app = closure smolGraph (lib.head (keysNamed smolGraph "odp-smol-app"));
  agents = lib.unique (
    map (p: p.name) (
      lib.filter (p: lib.any (d: smolGraph.${d}.name == "rsipstack") p.deps) app
    )
  );
  agentErrors = lib.optional (
    agents != [ "opendeskphone-sip" ]
  ) "odp-smol-app's SIP user agents are [${lib.concatStringsSep ", " agents}], not opendeskphone-sip alone";

  errors = sharedErrors ++ agentErrors;
in
runCommand "crate-graph" { } (
  if errors == [ ] then
    "touch $out"
  else
    ''
      cat >&2 <<'EOF'
      ${lib.concatLines errors}
      EOF
      exit 1
    ''
)
