# Kata Containers Deploy – Helm Chart

See the [installation guide](https://kata-containers.github.io/kata-containers/installation/#install-on-kubernetes-with-helm-recommended)
and [Helm configuration guide](https://kata-containers.github.io/kata-containers/helm-configuration/)
for deployment instructions and chart options.

The [kata-deploy RuntimeClass guide](https://kata-containers.github.io/kata-containers/kata-deploy-runtimeclasses/#choosing-a-runtimeclass)
describes every built-in RuntimeClass, its intended use, and its prerequisites
to help you select the configurations to deploy.

## Configuration-only prototype

The same chart accepts `mode: config-only` for an externally installed Kata
runtime. The default, `mode: install`, retains the existing installation behavior.
This prototype requires a newly built `kata-deploy` image containing the
`reconcile-config` action; released images do not contain this prototype.

Start with `kata-deploy/try-kata-config-only.values.yaml`. Replace its placeholder
image and node selector. Resolve the real base configuration file used by the
existing runtime handler and set its directory and file name explicitly:

```yaml
mode: config-only
image:
  reference: <your-registry>/kata-deploy
  tag: <prototype-image-tag>
nodeSelector:
  kubernetes.azure.com/agentpool: <your-kata-pool>
configOnly:
  configDir: /etc/kata-containers
  configFile: configuration.toml
  dropIn: |
    [runtime]
    enable_debug = true
```

The directory above is illustrative, not an AKS path contract. The base file must
be a regular file, not a symlink; use the resolved target's directory and name.
This mode assumes that the installed runtime supports `config.d` drop-ins beside
that file. Every base configuration sharing that directory will see the same
drop-ins, so use one release per configuration directory, not per file.

```bash
helm install kata-config ./kata-deploy \
  --namespace kata-config --create-namespace -f values.yaml --wait
# Edit values.yaml, then:
helm upgrade kata-config ./kata-deploy \
  --namespace kata-config -f values.yaml --wait
```

The chart creates a release state ConfigMap, a revision-specific immutable
ConfigMap, and a DaemonSet. The DaemonSet uses the existing `kata-deploy` binary,
mounts only the selected host configuration directory, and has no API token,
RBAC grants, privileged container, host root mount, or CRI socket. It validates
the base and override TOML syntax and atomically reconciles
`config.d/60-kata-deploy-config-only.toml` every
`configOnly.reconcileIntervalSeconds` (30 by default). New matching nodes receive
the same override; a deleted override is recreated. Base files, binaries, guest
artifacts, other drop-ins, containerd configuration, and RuntimeClasses are not
modified. Another release's override and symlinks are rejected rather than
overwritten.

Helm changes roll through the DaemonSet one unavailable node agent at a time.
Revision-specific ConfigMaps prevent a projected volume update from bypassing
that rollout. A readiness probe reports successful file reconciliation, **not**
runtime compatibility or workload readiness. Configuration errors leave the last
applied override in place and the agent unready. Existing sandboxes are not
reconfigured; this mode never restarts containerd or workloads.

### Reset and ownership

Pod termination deliberately leaves the override in place so upgrades and agent
restarts do not temporarily reset node configuration. To remove an override,
set `configOnly.dropIn: ""`, run `helm upgrade --wait`, and verify that the
DaemonSet has reconciled every target node **before** uninstalling. A plain
`helm uninstall` stops reconciliation but leaves applied overrides on nodes.
Nodes that were offline or no longer match the selector need explicit cleanup;
do not uninstall until those nodes are accounted for. Roll back configuration
by restoring the previous values and running `helm upgrade --wait`.

The chart rejects changing `mode`, `configOnly.configDir`, or
`configOnly.configFile` within a release. Reset the old override first and use a
separate release for another target. Keep the node selector stable; this
prototype does not clean overrides from nodes removed from the selection.

### Scope before production

This is a file-reconciliation prototype, not an AKS-supported configuration API.
It does not provide typed setting validation, runtime-version compatibility
checks, workload scheduling gates, automatic draining, restart orchestration, or
new runtime-handler registration. Unrestricted TOML is an administrator-level
interface, not a tenant-safe one. Validate supported settings with the runtime
owner and arrange node-bootstrap or scheduling integration before production
use; a DaemonSet readiness probe alone does not stop Kata pods from reaching a
new node before its override is applied.

Packaging is unchanged: `helm package ./kata-deploy` produces an OCI-compatible
chart package that a release pipeline can publish with `helm push`. No MCR
repository or image is provisioned by this prototype.
