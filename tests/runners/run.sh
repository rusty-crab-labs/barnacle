#!/usr/bin/env bash
# Runs one test runner's project with one retry, with the tool's latest
# release, and writes its reports and version to the output directory.
#
# Usage: tests/runners/run.sh <tool> [output directory]
# Tools: nextest, maven, gradle, gotestsum, pytest, vitest, jest.
set -euo pipefail

tool=${1:?usage: run.sh <tool> [output directory]}
mkdir -p "${2:-reports}"
out=$(cd "${2:-reports}" && pwd)
cd "$(dirname "$0")/$tool"

# Each project has a test that fails once and then passes; the tools that
# rerun it in a new process read its first attempt from this file.
markers=$(mktemp -d)
trap 'rm -rf "$markers"' EXIT
export RETRY_MARKER=$markers/attempted

# The projects have a test that always fails, so the runners exit non-zero;
# a missing report fails the check instead.
run() { "$@" || true; }

# The newest release in a Maven repository's metadata, milestones excluded.
latest_release() {
  curl -fsSL "$1" | grep -o '<version>[0-9.]*</version>' | sed 's/<[^>]*>//g' | sort -V | tail -1
}

case $tool in
  nextest)
    run cargo nextest run --profile ci
    cp target/nextest/ci/junit.xml "$out/nextest.xml"
    version=$(cargo nextest --version | head -1)
    ;;
  maven)
    surefire=$(latest_release https://repo.maven.apache.org/maven2/org/apache/maven/plugins/maven-surefire-plugin/maven-metadata.xml)
    run mvn -B -q verify "-Dsurefire.version=$surefire"
    cp target/surefire-reports/TEST-retry.RetryTest.xml "$out/surefire.xml"
    cp target/failsafe-reports/TEST-retry.RetryIT.xml "$out/failsafe.xml"
    version="Maven Surefire and Failsafe $surefire, $(mvn -v | head -1)"
    ;;
  gradle)
    retry=$(latest_release https://plugins.gradle.org/m2/org/gradle/test-retry/org.gradle.test-retry.gradle.plugin/maven-metadata.xml)
    for merge in false true; do
      rm -f "$RETRY_MARKER".*
      run gradle -q --no-daemon clean test "-PtestRetryVersion=$retry" "-PmergeReruns=$merge"
      name=$([ "$merge" = true ] && echo gradle-merge-reruns || echo gradle)
      cp build/test-results/test/TEST-retry.RetryTest.xml "$out/$name.xml"
    done
    version="$(gradle --version | grep '^Gradle'), org.gradle.test-retry $retry"
    ;;
  gotestsum)
    go install gotest.tools/gotestsum@latest
    gotestsum="$(go env GOPATH)/bin/gotestsum"
    run "$gotestsum" --junitfile "$out/gotestsum.xml" --rerun-fails=1 --packages=./...
    version="$("$gotestsum" --version), $(go version)"
    ;;
  pytest)
    export PYTHONDONTWRITEBYTECODE=1
    python3 -m venv .venv
    .venv/bin/pip install -q -U pytest pytest-rerunfailures
    run .venv/bin/pytest -p no:cacheprovider --reruns 1 --junitxml="$out/pytest-rerunfailures.xml"
    version="$(.venv/bin/pip list 2>/dev/null | grep -E '^pytest(-rerunfailures)? ' | tr -s ' ' | paste -sd, -)"
    ;;
  vitest)
    npm install -q --no-save --no-package-lock vitest@latest
    run npx vitest run --retry=1 --reporter=junit --reporter=json \
      "--outputFile.junit=$out/vitest-junit.xml" "--outputFile.json=$out/vitest.json"
    version=$(npx vitest --version)
    ;;
  jest)
    npm install -q --no-save --no-package-lock jest@latest jest-junit@latest
    JEST_JUNIT_OUTPUT_FILE="$out/jest-junit.xml" run npx jest --ci --reporters=jest-junit --json "--outputFile=$out/jest.json"
    version="Jest $(npx jest --version), jest-junit $(node -p 'require("jest-junit/package.json").version')"
    ;;
  *)
    echo "unknown tool: $tool" >&2
    exit 2
    ;;
esac

echo "$tool: $version" | tee "$out/versions-$tool.txt"
