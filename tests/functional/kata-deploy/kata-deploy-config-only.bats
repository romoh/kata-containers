#!/usr/bin/env bats
# Copyright (c) 2026 The Kata Containers Authors
#
# SPDX-License-Identifier: Apache-2.0
#
# Chart-only tests: no cluster, host changes, or container image required.

CHART_PATH="${BATS_TEST_DIRNAME:?}/../../../tools/packaging/kata-deploy/helm-chart/kata-deploy"
PROFILE="${CHART_PATH}/try-kata-config-only.values.yaml"

render_config() {
	helm template kata-config "${CHART_PATH}" --namespace kata-config \
		-f "${PROFILE}" "$@"
}

@test "config-only renders no installer, cleanup hooks, RuntimeClasses or RBAC" {
	local rendered
	rendered=$(render_config)
	echo "# Rendered resources: $(echo "${rendered}" | grep '^kind:' | tr '\n' ' ')" >&3
	[[ "$(echo "${rendered}" | grep '^kind:' | sort)" == "$(printf 'kind: ConfigMap\nkind: ConfigMap\nkind: DaemonSet')" ]]
	[[ "${rendered}" == *'"/usr/bin/kata-deploy", "reconcile-config"'* ]]
	[[ "${rendered}" != *'helm.sh/hook'* ]]
	[[ "${rendered}" != *'serviceAccountName:'* ]]
	[[ "${rendered}" != *'hostPID:'* ]]
	[[ "${rendered}" != *'privileged: true'* ]]
	[[ "${rendered}" == *'automountServiceAccountToken: false'* ]]
	[[ "$(echo "${rendered}" | grep -c 'hostPath:')" == 1 ]]
	[[ "${rendered}" == *'path: "/etc/kata-containers"'* ]]
	[[ "${rendered}" == *'type: Directory'* ]]
	[[ "${rendered}" != *'DirectoryOrCreate'* ]]
}

@test "config-only updates use revision-specific immutable configuration" {
	local first second first_name second_name
	first=$(render_config --set-string 'configOnly.dropIn=[runtime]')
	second=$(render_config --set-string 'configOnly.dropIn=[agent.kata]')
	first_name=$(echo "${first}" | grep -m1 '^  name:')
	second_name=$(echo "${second}" | grep -m1 '^  name:')
	[[ "${first_name}" != "${second_name}" ]]
	[[ "${first}" == *'immutable: true'* ]]
	[[ "${first}" == *'maxUnavailable: 1'* ]]
	[[ "${first}" == *'name: '"${first_name#  name: }"* ]]
	[[ "${second}" == *'name: '"${second_name#  name: }"* ]]
}

@test "config-only supports an explicit reset without rendering cleanup" {
	run render_config --set-string configOnly.dropIn=
	[[ "${status}" == 0 ]]
	[[ "${output}" == *'override.toml: ""'* ]]
	[[ "${output}" != *'cleanup-stage'* ]]
	[[ "${output}" != *'kind: Job'* ]]
}

@test "config-only rejects missing targeting and unsafe paths" {
	local setting
	for setting in \
		'nodeSelector=null' \
		'configOnly.configDir=' \
		'configOnly.configDir=/' \
		'configOnly.configDir=/etc/../kata' \
		'configOnly.configDir=/etc/kata/' \
		'configOnly.configFile=../configuration.toml' \
		'configOnly.configFile=config.d' \
		'configOnly.reconcileIntervalSeconds=0' \
		'configOnly.reconcileIntervalSeconds=1.5' \
		'image.tag='; do
		run render_config --set "${setting}"
		[[ "${status}" != 0 ]]
		[[ "${output}" == *'configOnly.'* || "${output}" == *'config-only mode requires'* ]]
	done
}

@test "config-only rejects installation features rather than silently owning them" {
	local setting
	for setting in \
		'node-feature-discovery.enabled=true' \
		'customRuntimes.enabled=true' \
		'monitor.enabled=true' \
		'containerd.userDropIn=[debug]' \
		'env.multiInstallSuffix=another'; do
		run render_config --set "${setting}"
		[[ "${status}" != 0 ]]
		[[ "${output}" == *'config-only mode cannot enable'* ]]
	done
}

@test "config-only refuses upgrades when target ownership cannot be verified" {
	run render_config --is-upgrade
	[[ "${status}" != 0 ]]
	[[ "${output}" == *'cannot verify the previous config-only target'* ]]
}

@test "install remains the default in both existing deployment modes" {
	local mode implicit explicit
	for mode in job daemonset; do
		implicit=$(helm template kata-deploy "${CHART_PATH}" --set "deploymentMode=${mode}")
		explicit=$(helm template kata-deploy "${CHART_PATH}" --set "deploymentMode=${mode}" --set mode=install)
		[[ "${implicit}" == "${explicit}" ]]
		[[ "${implicit}" == *'kind: RuntimeClass'* ]]
		[[ "${implicit}" == *'kind: ClusterRole'* ]]
		[[ "${implicit}" != *'reconcile-config'* ]]
	done
	run helm template kata-deploy "${CHART_PATH}" --set mode=unknown
	[[ "${status}" != 0 ]]
	[[ "${output}" == *'mode must be install or config-only'* ]]
}
