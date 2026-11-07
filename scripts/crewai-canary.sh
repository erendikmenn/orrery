#!/usr/bin/env bash
# Repeats the CrewAI exclusion gate and the offline crew against the latest
# CrewAI and its OpenInference instrumentation, in a scratch copy of the pinned
# environment. It uses no model and no key. Nothing here changes the repository.
#
# A failure says upstream moved: a person reviews the change before any pin bump
# (ADR 0020). It runs nightly and never blocks a push.
set -euo pipefail

cd "$(dirname "$0")/.."

project=python/lab/envs/crewai
work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT

cp "${project}/uv.lock" "${work}/uv.lock"
sed -E 's/"(crewai|openinference-instrumentation-crewai)==[^"]+"/"\1"/' \
  "${project}/pyproject.toml" >"${work}/pyproject.toml"
if [ "$(grep -cE '"(crewai|openinference-instrumentation-crewai)"' "${work}/pyproject.toml")" != 2 ]; then
  echo "error: the two pins to lift are not in ${project}/pyproject.toml" >&2
  exit 1
fi

packages=(crewai crewai-core crewai-cli openinference-instrumentation-crewai)
upgrades=()
for package in "${packages[@]}"; do
  upgrades+=(--upgrade-package "${package}")
done
uv lock --project "${work}" "${upgrades[@]}"
uv sync --project "${work}" --locked --group test

locked_version() {
  awk -v name="name = \"$2\"" \
    '$0 == name { getline; gsub(/version = |"/, ""); print; exit }' "$1"
}
for package in "${packages[@]}"; do
  printf '%s: pinned %s, latest %s\n' "${package}" \
    "$(locked_version "${project}/uv.lock" "${package}")" \
    "$(locked_version "${work}/uv.lock" "${package}")"
done

run() {
  uv run --project "${work}" --locked --group test python "$@"
}
run python/tools/check_lab_exclusions.py --inspect "${project}" --allow-version-drift
run python/lab/checks/crewai_env.py
