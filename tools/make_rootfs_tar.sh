#!/bin/bash
# 生成 rootfs.tar.gz：包含 stdlib 预编译 pyc（qemu 侧 compileall，vela 跳过源码 compile）
# 用法: tools/make_rootfs_tar.sh [rootfs_dir]（默认 target/rootfs）
set -e
ROOTFS=${1:-target/rootfs}
# 1) host 侧 qemu 预编译 pyc（unchecked-hash，绕过 mtime 校验）
cd $ROOTFS
timeout 900 qemu-aarch64 -L /usr/aarch64-linux-gnu /tmp/Python-3.12.8/python -m compileall -q -f --invalidation-mode unchecked-hash usr/lib/python3.12 || true
# 2) 打包
tar czf /workspace/android-terminal/app/src/main/assets/rootfs.tar.gz .
echo ROOTFS_TAR_OK $(du -sh /workspace/android-terminal/app/src/main/assets/rootfs.tar.gz)
