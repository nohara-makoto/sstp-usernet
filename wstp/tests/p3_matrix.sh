#!/usr/bin/env bash
# $1=front_win $2=server_win $3=size $4=label
FWIN=$1 SWIN=$2 SIZE=${3:-20971520} bash /tmp/opencode/p3_repro.sh 2>&1 | grep -E 'RESULT'
