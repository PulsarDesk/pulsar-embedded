# Clang/lld 18 for the compile + link stage of build.sh (USE_DOCKER_LLVM18=1).
# LLVM 18 is the version the reference pipeline (ProsperoLight) was validated with on consoles.
# The image holds no project files; build.sh mounts the application, the SDK and the linker
# script. Clang cross-compiles to x86_64-sie-ps5 on any host architecture.
FROM debian:trixie
RUN apt-get update \
    && apt-get install -y --no-install-recommends clang-18 lld-18 llvm-18 \
    && rm -rf /var/lib/apt/lists/*
