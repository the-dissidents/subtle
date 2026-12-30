#!/usr/bin/env bash
# Regression tests for FFMPEG_PROXY handling in build-with-ffmpeg-cache.sh.
# Verifies three modes: unset (default proxy), explicit empty (direct/no proxy),
# and explicit custom proxy.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="${SCRIPT_DIR}/build-with-ffmpeg-cache.sh"

TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "${TMP_ROOT}"' EXIT

FAKE_BIN="${TMP_ROOT}/bin"
mkdir -p "${FAKE_BIN}"

cat > "${FAKE_BIN}/git" <<'EOF'
#!/usr/bin/env bash
printf '%s
' "$*" > "${TEST_GIT_LOG}"
# Simulate a valid cloned FFmpeg checkout at the last argument path.
dest="${@: -1}"
mkdir -p "${dest}/.git"
: > "${dest}/configure"
EOF
chmod +x "${FAKE_BIN}/git"

cat > "${FAKE_BIN}/cargo" <<'EOF'
#!/usr/bin/env bash
{
  printf 'http_proxy=%s
' "${http_proxy-__UNSET__}"
  printf 'https_proxy=%s
' "${https_proxy-__UNSET__}"
  printf 'HTTP_PROXY=%s
' "${HTTP_PROXY-__UNSET__}"
  printf 'HTTPS_PROXY=%s
' "${HTTPS_PROXY-__UNSET__}"
} > "${TEST_CARGO_LOG}"
EOF
chmod +x "${FAKE_BIN}/cargo"

run_case() {
  local name="$1"
  local mode="$2"
  local value="$3"
  local expected="$4"

  local case_dir="${TMP_ROOT}/${name}"
  local cache_dir="${case_dir}/cache"
  local git_log="${case_dir}/git.log"
  local cargo_log="${case_dir}/cargo.log"
  mkdir -p "${case_dir}"

  local env_args=(
    -u http_proxy -u https_proxy -u HTTP_PROXY -u HTTPS_PROXY
    "PATH=${FAKE_BIN}:${PATH}"
    "FFMPEG_CACHE_DIR=${cache_dir}"
    "FFMPEG_VERSION=7.1"
    "TEST_GIT_LOG=${git_log}"
    "TEST_CARGO_LOG=${cargo_log}"
  )
  if [[ "${mode}" == "unset" ]]; then
    env_args=(-u FFMPEG_PROXY "${env_args[@]}")
  else
    env_args+=("FFMPEG_PROXY=${value}")
  fi

  env "${env_args[@]}" bash "${TARGET}" check >/dev/null 2>&1

  local git_args cargo_env
  git_args="$(cat "${git_log}")"
  cargo_env="$(cat "${cargo_log}")"

  if [[ -z "${expected}" ]]; then
    if [[ "${git_args}" == *"http.proxy="* || "${git_args}" == *"https.proxy="* ]]; then
      printf 'FAIL [%s]: expected no git proxy args, got: %s
' "${name}" "${git_args}" >&2
      return 1
    fi
    if [[ "${cargo_env}" != $'http_proxy=__UNSET__
https_proxy=__UNSET__
HTTP_PROXY=__UNSET__
HTTPS_PROXY=__UNSET__' ]]; then
      printf 'FAIL [%s]: expected unset cargo proxy env, got:
%s
' "${name}" "${cargo_env}" >&2
      return 1
    fi
  else
    if [[ "${git_args}" != *"-c http.proxy=${expected} -c https.proxy=${expected}"* ]]; then
      printf 'FAIL [%s]: expected git proxy %s, got: %s
' "${name}" "${expected}" "${git_args}" >&2
      return 1
    fi
    local want_env
    want_env="$(printf 'http_proxy=%s
https_proxy=%s
HTTP_PROXY=%s
HTTPS_PROXY=%s' "${expected}" "${expected}" "${expected}" "${expected}")"
    if [[ "${cargo_env}" != "${want_env}" ]]; then
      printf 'FAIL [%s]: expected cargo proxy env %s, got:
%s
' "${name}" "${expected}" "${cargo_env}" >&2
      return 1
    fi
  fi

  printf 'PASS [%s]
' "${name}"
}

run_case "unset-default-proxy" "unset" "" "http://127.0.0.1:7890"
run_case "explicit-empty-disables-proxy" "set" "" ""
run_case "explicit-custom-proxy" "set" "http://10.0.0.1:3128" "http://10.0.0.1:3128"
