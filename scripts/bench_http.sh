#!/usr/bin/env bash
# Stoke CMS Live HTTP Throughput & p99 Latency Benchmark Script (T6.2)
#
# Read-only HTTP benchmark against a running `stoke` server covering:
#   1. Uncached HTML SSR (query-param cache bypass)
#   2. Cached HTML (200 OK warm cache hit)
#   3. Cached HTML Conditional Request (If-None-Match -> 304 Not Modified)
#   4. Public Content API (/api/v1/content/collections/<handle>)
#   5. XML Sitemap (/sitemap.xml)
#
# Usage:
#   ./scripts/bench_http.sh
#   BASE_URL=http://127.0.0.1:8000 DURATION=10s CONCURRENCY=32 ./scripts/bench_http.sh
#   ./scripts/bench_http.sh --smoke    # curl-only single-request header/latency check

set -euo pipefail

BASE_URL="${BASE_URL:-http://127.0.0.1:8000}"
BASE_URL="${BASE_URL%/}"
DURATION="${DURATION:-10s}"
CONCURRENCY="${CONCURRENCY:-32}"
ARTICLE_PATH="${ARTICLE_PATH:-/articles}"
COLLECTION_HANDLE="${COLLECTION_HANDLE:-articles}"
SMOKE_ONLY="false"

for arg in "$@"; do
  case "$arg" in
    --smoke)
      SMOKE_ONLY="true"
      ;;
    -h|--help)
      cat <<EOF
Stoke CMS Live HTTP Benchmark Script

Environment variables:
  BASE_URL           Target Stoke server origin (default: http://127.0.0.1:8000)
  DURATION           Load duration per endpoint (default: 10s)
  CONCURRENCY        Concurrent HTTP connections/workers (default: 32)
  ARTICLE_PATH       Public HTML path to benchmark (default: /articles)
  COLLECTION_HANDLE  Collection handle for /api/v1/content/collections/<handle> (default: articles)

Flags:
  --smoke            Run read-only curl verification & single-request timings without a load generator
  -h, --help         Show this help message
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $arg (use --help for usage)" >&2
      exit 2
      ;;
  esac
done

if ! command -v curl >/dev/null 2>&1; then
  echo "Error: curl is required for preflight and ETag discovery." >&2
  exit 1
fi

echo "==> Stoke CMS Live HTTP Benchmark"
echo "    BASE_URL          = ${BASE_URL}"
echo "    DURATION          = ${DURATION}"
echo "    CONCURRENCY       = ${CONCURRENCY}"
echo "    ARTICLE_PATH      = ${ARTICLE_PATH}"
echo "    COLLECTION_HANDLE = ${COLLECTION_HANDLE}"
echo ""

# Preflight health/reachability check (read-only)
HTTP_UP="$(curl -sS -o /dev/null -w '%{http_code}' "${BASE_URL}/up" || true)"
if [[ "${HTTP_UP}" != "200" ]]; then
  echo "Error: Stoke server did not return 200 on ${BASE_URL}/up (got '${HTTP_UP:-unreachable}')." >&2
  echo "Start Stoke first (e.g. 'cargo run --release' or 'laravel dev') and re-run this script." >&2
  exit 1
fi

# Warm the HTML route and extract its strong ETag for conditional 304 benchmarking.
TMP_HEADERS="$(mktemp)"
trap 'rm -f "${TMP_HEADERS}"' EXIT

WARM_CODE="$(curl -sS -D "${TMP_HEADERS}" -o /dev/null -w '%{http_code}' "${BASE_URL}${ARTICLE_PATH}")"
if [[ "${WARM_CODE}" != "200" ]]; then
  echo "Error: expected HTTP 200 on ${BASE_URL}${ARTICLE_PATH}, got ${WARM_CODE}." >&2
  exit 1
fi

ETAG_VALUE="$(awk 'BEGIN{IGNORECASE=1} /^etag:/ {sub(/^[^:]*:[[:space:]]*/, ""); sub(/\r$/, ""); print; exit}' "${TMP_HEADERS}")"
if [[ -z "${ETAG_VALUE}" ]]; then
  echo "Warning: no ETag header returned by ${BASE_URL}${ARTICLE_PATH}; 304 conditional check will use a placeholder ETag." >&2
  ETAG_VALUE='"missing-etag"'
fi

# Second pass to verify cache header & 304 behavior.
HIT_STATUS="$(curl -sS -o /dev/null -w '%{http_code}' "${BASE_URL}${ARTICLE_PATH}")"
COND_STATUS="$(curl -sS -o /dev/null -w '%{http_code}' -H "If-None-Match: ${ETAG_VALUE}" "${BASE_URL}${ARTICLE_PATH}")"
API_URL="${BASE_URL}/api/v1/content/collections/${COLLECTION_HANDLE}"
SITEMAP_URL="${BASE_URL}/sitemap.xml"
UNCACHED_URL="${BASE_URL}${ARTICLE_PATH}?_bench_uncached=1"
CACHED_URL="${BASE_URL}${ARTICLE_PATH}"

echo "==> Preflight verified:"
echo "    GET ${ARTICLE_PATH} (warm)        -> HTTP ${HIT_STATUS} (ETag: ${ETAG_VALUE})"
echo "    GET ${ARTICLE_PATH} (304 check)   -> HTTP ${COND_STATUS}"
echo ""

run_smoke_curl() {
  local label="$1"
  local url="$2"
  local extra_header="${3:-}"
  printf "  %-42s " "${label}"
  if [[ -n "${extra_header}" ]]; then
    curl -sS -o /dev/null -H "${extra_header}" \
      -w "status=%{http_code} total=%{time_total}s bytes=%{size_download}\n" \
      "${url}"
  else
    curl -sS -o /dev/null \
      -w "status=%{http_code} total=%{time_total}s bytes=%{size_download}\n" \
      "${url}"
  fi
}

if [[ "${SMOKE_ONLY}" == "true" ]]; then
  echo "==> Smoke timings (single-request curl):"
  run_smoke_curl "1. Uncached HTML (cache bypass)" "${UNCACHED_URL}"
  run_smoke_curl "2. Cached HTML (200 OK)" "${CACHED_URL}"
  run_smoke_curl "3. Cached HTML (If-None-Match / 304)" "${CACHED_URL}" "If-None-Match: ${ETAG_VALUE}"
  run_smoke_curl "4. Content API (${COLLECTION_HANDLE})" "${API_URL}"
  run_smoke_curl "5. XML Sitemap (/sitemap.xml)" "${SITEMAP_URL}"
  exit 0
fi

TOOL=""
if command -v oha >/dev/null 2>&1; then
  TOOL="oha"
elif command -v wrk >/dev/null 2>&1; then
  TOOL="wrk"
elif command -v hey >/dev/null 2>&1; then
  TOOL="hey"
fi

if [[ -z "${TOOL}" ]]; then
  echo "No HTTP load generator (oha, wrk, or hey) was found in PATH." >&2
  echo "" >&2
  echo "Install one of the following and re-run ./scripts/bench_http.sh:" >&2
  echo "  brew install oha     # Recommended (Rust, native p50/p95/p99 histograms)" >&2
  echo "  brew install wrk     # Classic C HTTP benchmark tool" >&2
  echo "  brew install hey     # Go HTTP load generator" >&2
  echo "" >&2
  echo "Running single-request curl smoke check instead:" >&2
  echo ""
  run_smoke_curl "1. Uncached HTML (cache bypass)" "${UNCACHED_URL}"
  run_smoke_curl "2. Cached HTML (200 OK)" "${CACHED_URL}"
  run_smoke_curl "3. Cached HTML (If-None-Match / 304)" "${CACHED_URL}" "If-None-Match: ${ETAG_VALUE}"
  run_smoke_curl "4. Content API (${COLLECTION_HANDLE})" "${API_URL}"
  run_smoke_curl "5. XML Sitemap (/sitemap.xml)" "${SITEMAP_URL}"
  exit 0
fi

echo "==> Detected HTTP load generator: ${TOOL}"
echo ""

run_bench() {
  local label="$1"
  local url="$2"
  local header="${3:-}"

  echo "------------------------------------------------------------------------"
  echo "Endpoint: ${label}"
  echo "URL:      ${url}"
  if [[ -n "${header}" ]]; then
    echo "Header:   ${header}"
  fi
  echo "------------------------------------------------------------------------"

  case "${TOOL}" in
    oha)
      if [[ -n "${header}" ]]; then
        oha --no-tui -z "${DURATION}" -c "${CONCURRENCY}" -H "${header}" "${url}"
      else
        oha --no-tui -z "${DURATION}" -c "${CONCURRENCY}" "${url}"
      fi
      ;;
    wrk)
      local threads=4
      if (( CONCURRENCY < threads )); then
        threads="${CONCURRENCY}"
      fi
      if [[ -n "${header}" ]]; then
        wrk -t"${threads}" -c"${CONCURRENCY}" -d"${DURATION}" --latency -H "${header}" "${url}"
      else
        wrk -t"${threads}" -c"${CONCURRENCY}" -d"${DURATION}" --latency "${url}"
      fi
      ;;
    hey)
      if [[ -n "${header}" ]]; then
        hey -z "${DURATION}" -c "${CONCURRENCY}" -H "${header}" "${url}"
      else
        hey -z "${DURATION}" -c "${CONCURRENCY}" "${url}"
      fi
      ;;
  esac
  echo ""
}

run_bench "1. Uncached HTML SSR (query bypass)" "${UNCACHED_URL}"
run_bench "2. Cached HTML (200 OK)" "${CACHED_URL}"
run_bench "3. Cached HTML Conditional (If-None-Match -> 304)" "${CACHED_URL}" "If-None-Match: ${ETAG_VALUE}"
run_bench "4. Public Content API (/api/v1/content/collections/${COLLECTION_HANDLE})" "${API_URL}"
run_bench "5. XML Sitemap (/sitemap.xml)" "${SITEMAP_URL}"

echo "==> HTTP benchmark complete."
