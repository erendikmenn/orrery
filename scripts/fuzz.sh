#!/usr/bin/env bash
# Fuzzes one target with AFL++ through cargo-afl, or works on the corpora
# (fuzz/README.md). Runs natively on Linux as an ordinary user: it changes no
# host setting, so it tolerates what afl-system-config would have changed.
#
# Usage: scripts/fuzz.sh <target> [seconds]    fuzz for a budget (default 60)
#                                              (api_v1_openapi starts a stack)
#        scripts/fuzz.sh --list                the target names
#        scripts/fuzz.sh --build               build the instrumented binaries
#        scripts/fuzz.sh --replay              replay the corpora (no AFL++)
#        scripts/fuzz.sh --seeds               rewrite the deterministic seeds
#        scripts/fuzz.sh --cmin <target>       minimize a corpus in place
#        scripts/fuzz.sh --reproduce <target> <file>...
#                                              print a crash's panic (no AFL++)
#
# A run writes under target/fuzz/: AFL++'s state in <target>/, its log in
# logs/<target>-<UTC time>.log. A run resumes the queue the last one left, so
# the corpus grows from run to run; `rm -rf target/fuzz/<target>` starts over.
# It fails when the run left a crash or a hang, or, for api_v1_openapi, when
# Schemathesis reports a failure.
set -euo pipefail

cd "$(dirname "$0")/.."

root="$(pwd)"
build_dir="${root}/target/fuzz/afl"
out_root="${root}/target/fuzz"
log_root="${root}/target/fuzz/logs"

# The plan's -rss_limit_mb=1024 is AFL++'s address-space limit, in MiB; the
# single-allocation limit (-malloc_limit_mb=512) is fuzz/src/alloc.rs.
memory_limit_mb="${ORRERY_FUZZ_MEMORY_MB:-1024}"
# A hang is an input slower than this (ms), so a decoder that goes quadratic
# on a small input is a finding.
timeout_ms="${ORRERY_FUZZ_TIMEOUT_MS:-2000}"

targets() {
  sed -n 's/^name = "\([a-z0-9_]*\)"$/\1/p' fuzz/Cargo.toml | grep -v '^orrery'
  echo api_v1_openapi
}

dictionary_of() {
  case "$1" in
    langsmith_multipart | datasets_multipart) echo fuzz/dict/multipart.dict ;;
    langsmith_filter | filter_sql) echo fuzz/dict/filter.dict ;;
    otlp_proto | otlp_json | otlp_normalize) echo fuzz/dict/otlp.dict ;;
    *) echo fuzz/dict/json.dict ;;
  esac
}

require_afl() {
  if ! cargo afl --version >/dev/null 2>&1; then
    echo "error: cargo-afl is missing: cargo install cargo-afl --version 0.18.2 --locked" >&2
    exit 1
  fi
}

# AFL++'s own tools. `cargo afl fuzz` always adds `-c0`, a CMPLOG run per queue
# entry, which a binary built on stable has no instrumentation for.
afl_tool() {
  local version
  version="$(rustc -V | cut -d' ' -f2)"
  find "${XDG_DATA_HOME:-${HOME}/.local/share}/afl.rs" -path "*/rustc-${version}-*/afl/bin/$1" |
    sort | tail -n 1
}

build() {
  require_afl
  cargo afl build --manifest-path fuzz/Cargo.toml --release --features afl --bins --locked \
    --target-dir "${build_dir}"
}

afl_environment() {
  # What afl-system-config would change is not ours to change on a shared
  # machine: tolerate the CPU governor and the core_pattern pipe.
  export AFL_SKIP_CPUFREQ=1
  export AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1
  export AFL_NO_AFFINITY=1
  export AFL_NO_UI=1
}

fuzz() {
  local target="$1" seconds="$2"
  if ! targets | grep -x "${target}" >/dev/null; then
    echo "error: no target ${target} (scripts/fuzz.sh --list)" >&2
    exit 2
  fi
  [ -x "${build_dir}/release/${target}" ] || build
  afl_environment
  local out="${out_root}/${target}"
  local log
  log="${log_root}/${target}-$(date -u +%Y%m%dT%H%M%SZ).log"
  mkdir -p "${out}" "${log_root}"
  # The queue carries over: AFL++ imports it, recalibrates it against a new
  # binary, and moves the last run's crashes and hangs to crashes.<time> and
  # hangs.<time>. Its statistics carry over too, so report() takes the
  # difference.
  export AFL_AUTORESUME=1
  local stats="${out}/default/fuzzer_stats" before_execs=0 before_seconds=0
  if [ -f "${stats}" ]; then
    before_execs="$(stat_of execs_done "${stats}")"
    before_seconds="$(stat_of run_time "${stats}")"
  fi
  echo "fuzzing ${target} for ${seconds} s; log: ${log}"
  nice -n 10 "$(afl_tool afl-fuzz)" -i "fuzz/corpus/${target}" -o "${out}" -x "$(dictionary_of "${target}")" \
    -m "${memory_limit_mb}" -t "${timeout_ms}" -V "${seconds}" -- \
    "${build_dir}/release/${target}" >"${log}" 2>&1 || {
    tail -n 20 "${log}" >&2
    echo "error: afl-fuzz failed for ${target}; log: ${log}" >&2
    exit 1
  }
  report "${target}" "${log}" "${before_execs}" "${before_seconds}"
}

stop_stack() {
  if [ -n "${orrery_pid}" ]; then
    kill "${orrery_pid}" 2>/dev/null || true
    wait "${orrery_pid}" 2>/dev/null || true
  fi
  docker compose -p "${COMPOSE_PROJECT_NAME}" -f deploy/docker-compose.yml down -v >/dev/null 2>&1 || true
}

# F-24 is not an AFL++ target: Schemathesis explores /api/v1 from
# api/openapi.yaml over HTTP, against a real orrery on an isolated stack, with
# its stateful links on. It stops the stack it started, by name.
fuzz_openapi() {
  local seconds="$1"
  # shellcheck disable=SC1091
  . scripts/lib/campaign-guard.sh
  ORRERY_CAMPAIGN_SUITE=fuzz campaign_guard
  local out="${out_root}/api_v1_openapi" log
  log="${log_root}/api_v1_openapi-$(date -u +%Y%m%dT%H%M%SZ).log"
  mkdir -p "${out}" "${log_root}"
  # Globals: the trap runs after this function has returned.
  orrery_pid=""
  trap stop_stack EXIT
  cargo build --locked -p orrery-server
  docker compose -p "${COMPOSE_PROJECT_NAME}" -f deploy/docker-compose.yml up -d --wait
  # The tenant's key exists only in this process's environment; the seed
  # script and Schemathesis read it from there.
  ORRERY_FUZZ_API_KEY="$(fresh_api_key)"
  export ORRERY_FUZZ_API_KEY
  ORRERY_BOOTSTRAP_API_KEY="${ORRERY_FUZZ_API_KEY}" ORRERY_MASTER_KEY="$(head -c 32 /dev/urandom | base64)" \
    ORRERY_BLOB_URL="file://${out}/blobs" \
    ./target/debug/orrery --role all --listen "${ORRERY_LISTEN}" \
    --otlp-grpc-listen "${ORRERY_OTLP_GRPC_LISTEN}" >"${out}/orrery.log" 2>&1 &
  orrery_pid=$!
  for _ in $(seq 1 300); do
    curl -fsS "${ORRERY_ENDPOINT}/healthz" >/dev/null 2>&1 && break
    kill -0 "${orrery_pid}" 2>/dev/null || break
    sleep 0.1
  done
  if ! curl -fsS "${ORRERY_ENDPOINT}/healthz" >/dev/null 2>&1; then
    echo "error: orrery did not start; log: ${out}/orrery.log" >&2
    exit 1
  fi
  uv run --project fuzz/openapi --group test --locked python fuzz/openapi/seed.py \
    "${ORRERY_ENDPOINT}" "${out}/schemathesis.toml"
  echo "fuzzing api_v1_openapi for ${seconds} s; log: ${log}"
  # The destructive operations run last, in their own short phase: they would
  # delete the seeded resources every other operation exercises. A failure
  # of either phase fails the run.
  local status=0 delete_seconds=$((seconds / 6))
  [ "${delete_seconds}" -ge 30 ] || delete_seconds=30
  schemathesis_run "${out}/schemathesis.toml" "$((seconds - delete_seconds))" "${out}/junit.xml" \
    --exclude-method DELETE >"${log}" 2>&1 || status=$?
  tail -n 30 "${log}"
  local delete_log="${log%.log}-delete.log"
  schemathesis_run "${out}/schemathesis.toml" "${delete_seconds}" "${out}/junit-delete.xml" \
    --include-method DELETE >"${delete_log}" 2>&1 || status=$?
  tail -n 12 "${delete_log}"
  if [ "${status}" != 0 ]; then
    echo "error: api_v1_openapi failed (${status}); log: ${log}" >&2
    exit 1
  fi
}

# Schemathesis against /api/v1 with the seeded config: extra arguments select
# the operations.
schemathesis_run() {
  local config="$1" seconds="$2" junit="$3"
  shift 3
  nice -n 10 uv run --project fuzz/openapi --group test --locked schemathesis --config-file "${config}" \
    run api/openapi.yaml --url "${ORRERY_ENDPOINT}/api/v1" \
    --checks not_a_server_error,response_schema_conformance \
    --phases examples,coverage,fuzzing,stateful --max-time "${seconds}" --workers 2 \
    --continue-on-failure --no-color --generation-database none \
    --generation-with-security-parameters false --report junit --report-junit-path "${junit}" "$@"
}

# A random API key in the format `orrery admin` issues (orr_<prefix>_<secret>);
# it is only ever passed through the environment.
fresh_api_key() {
  local prefix secret
  prefix="$(head -c 8 /dev/urandom | base32 | tr -d '=' | tr '[:upper:]' '[:lower:]' | cut -c1-12)"
  secret="$(head -c 32 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=')"
  printf 'orr_%s_%s' "${prefix}" "${secret}"
}

stat_of() {
  sed -n "s/^$1 *: *//p" "$2" | head -n 1
}

report() {
  local target="$1" log="$2" before_execs="$3" before_seconds="$4"
  local run="${out_root}/${target}/default"
  local crashes hangs execs seconds
  crashes="$(find "${run}/crashes" -type f -name 'id:*' | wc -l | tr -d ' ')"
  # AFL++ drops a seed that crashes at its dry run and goes on without it.
  crashes="$((crashes + $(grep -ac 'program crashed with one of the test cases' "${log}" || true)))"
  hangs="$(find "${run}/hangs" -type f -name 'id:*' | wc -l | tr -d ' ')"
  execs="$(stat_of execs_done "${run}/fuzzer_stats")"
  seconds="$(stat_of run_time "${run}/fuzzer_stats")"
  {
    echo "target=${target}"
    echo "run_seconds=$((seconds - before_seconds))"
    echo "run_execs=$((execs - before_execs))"
    echo "execs_done=${execs}"
    echo "execs_per_sec=$(stat_of execs_per_sec "${run}/fuzzer_stats")"
    echo "corpus_count=$(stat_of corpus_count "${run}/fuzzer_stats")"
    echo "edges_found=$(stat_of edges_found "${run}/fuzzer_stats")"
    echo "bitmap_cvg=$(stat_of bitmap_cvg "${run}/fuzzer_stats")"
    echo "run_time=${seconds}"
    echo "crashes=${crashes}"
    echo "hangs=${hangs}"
  } | tee -a "${log}"
  if [ "${crashes}" != 0 ] || [ "${hangs}" != 0 ]; then
    echo "error: ${target} left ${crashes} crashes and ${hangs} hangs in ${run}" >&2
    exit 1
  fi
}

cmin() {
  local target="$1"
  [ -x "${build_dir}/release/${target}" ] || build
  afl_environment
  local kept="${out_root}/${target}/cmin"
  rm -rf "${kept}"
  mkdir -p "${out_root}/${target}"
  local inputs="fuzz/corpus/${target}"
  # The queue of the last run holds what it found; a target with none
  # minimizes its committed corpus.
  if [ -d "${out_root}/${target}/default/queue" ]; then
    inputs="${out_root}/${target}/default/queue"
  fi
  nice -n 10 "$(afl_tool afl-cmin)" -i "${inputs}" -o "${kept}" -m "${memory_limit_mb}" -t "${timeout_ms}" -- \
    "${build_dir}/release/${target}"
  local size
  size="$(du -sm "${kept}" | cut -f1)"
  if [ "${size}" -gt 10 ]; then
    echo "error: ${target}'s corpus is ${size} MiB, over the 10 MiB to commit" >&2
    exit 1
  fi
  rm -rf "fuzz/corpus/${target}"
  mkdir -p "fuzz/corpus/${target}"
  for input in "${kept}"/*; do
    cp "${input}" "fuzz/corpus/${target}/$(sha256sum "${input}" | cut -c1-16)"
  done
}

case "${1:-}" in
  "" | -h | --help)
    sed -n '2,/^set -euo/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'
    ;;
  --list) targets ;;
  --build) build ;;
  --replay)
    cargo test --manifest-path fuzz/Cargo.toml --locked --lib --target-dir target/fuzz/replay
    ;;
  --seeds)
    cargo run --manifest-path fuzz/Cargo.toml --locked --target-dir target/fuzz/replay --bin seeds -- \
      write fuzz/corpus
    ;;
  --cmin) cmin "${2:?usage: scripts/fuzz.sh --cmin <target>}" ;;
  --reproduce)
    shift
    cargo run --manifest-path fuzz/Cargo.toml --locked --target-dir target/fuzz/replay --bin replay -- "$@"
    ;;
  api_v1_openapi) fuzz_openapi "${2:-60}" ;;
  *) fuzz "$1" "${2:-60}" ;;
esac
