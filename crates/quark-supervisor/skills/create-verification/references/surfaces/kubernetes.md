# Service on Kubernetes

Use this when what matters is how it runs in a cluster: charts, operators, probes, roles, scaling. When only the service's answers matter, the [backend service](service.md) recipe is faster.

**Launch and isolate.** A namespace for this run alone, in a local cluster (kind, k3d, minikube) or a cluster the Project set aside for previews. Build the images from this checkout, tag them with the commit, load or push them, and deploy with the repo's own chart or manifests. Custom resource definitions, cluster roles and webhooks belong to the whole cluster: when the change touches them, use a cluster of its own.

Name the context in every command (`kubectl --context <c> -n <ns>`); never trust the current one. The doctor refuses a context that is not on the driver's list, so that a wrong one can never be a production cluster.

**Doctor.** The context is allowed, the namespace carries this run's label, every deployment has finished rolling out, and its pods run the image of this commit.

**Drive.** Reach it as its users do: through the ingress or gateway, or `kubectl port-forward` with a local port the system picks. For an operator, the user's act is applying a resource: apply, change and delete it. Try what the cluster will do: delete a pod, roll out the version before and this one over it.

**Evidence.** The responses, the resource's status and conditions, `kubectl get` before and after, the namespace's events, the logs of the pods involved, and the difference between the manifests of main and of the change.

**Traps.** Ready is not working. Logs of a pod that restarted need `--previous`. Cleanup deletes the namespace and waits until it is gone; a finalizer that hangs there is a finding.
