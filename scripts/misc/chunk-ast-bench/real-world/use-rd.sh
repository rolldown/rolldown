#!/bin/bash
# use-rd.sh <main|poc|stock>: point Outline's and n8n editor-ui's vite at a rolldown build.
set -e
case $1 in main) T=/home/user/rd-main/packages/rolldown;; poc) T=/home/user/rd-poc/packages/rolldown;; stock) T=;; *) exit 1;; esac
O=/home/user/outline/node_modules/rolldown
N=/home/user/n8n/node_modules/.pnpm/vite@8.4.0_@types+node@20.19.41_esbuild@0.28.1_jiti@2.6.1_sass-embedded@1.98.0_sass@1.9_a92656a0279e70a077110ff012d56eb7/node_modules/rolldown
rm -f $O $N
if [ -z "$T" ]; then ln -s rolldown.stock $O; ln -s ../../rolldown@1.3.4/node_modules/rolldown $N; else ln -s $T $O; ln -s $T $N; fi
