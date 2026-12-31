{ aws-lc }:

aws-lc.overrideAttrs (old: {
  preConfigure = (old.preConfigure or "") + ''
    $CC -std=c11 -D_DEFAULT_SOURCE -fPIC -O2 -c ${./older_glibc.c} -o "$NIX_BUILD_TOP/older_glibc.o"
    export NIX_LDFLAGS="$NIX_LDFLAGS $NIX_BUILD_TOP/older_glibc.o"
  '';
})
