# dependencies needed by the default build configuration
# (the other entries in build.zig.zon are lazy and unused; regenerate
# hashes with `nix store prefetch-file --json --unpack <url>` if needed)
{
  linkFarm,
  fetchzip,
}:
linkFarm "zig-packages" [
  {
    name = "thermit-0.1.0-wTQBCEizAADugpfYHoTIPKDci7NA2D5GAwVeGIbnHJbO";
    path = fetchzip {
      url = "https://github.com/gingerfocus/thermit/archive/6ee896bb90d377eb4d5a12ddfea08eb7ed38b694.tar.gz";
      hash = "sha256-QmynUnVQ0cElisEkEgWeHumJWhbsWW1e6XFNh2g2Il8=";
    };
  }
]
