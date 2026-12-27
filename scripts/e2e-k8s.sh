#!/bin/bash
# Kubernetes tests with the real kubectl and Helm. Needs a running VM without a cluster: `firdock start`. Makes a
# cluster and deletes it afterwards. The VM downloads about 90 MB for it, and 60 MB for Helm.
cd "$(dirname "$0")/.."
D="$PWD/target/release/firdock"; DATA="${FIRDOCK_HOME:-$HOME/.firdock-dev}"
export DOCKER_HOST="unix://$DATA/run/docker.sock"
unset DOCKER_CONTEXT KUBECONFIG; export BUILDX_BUILDER=default
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:500}"; fi
}
k() { "$D" kubectl "$@"; }
vm() { docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n sh -c "$1"; }
until_is() { local want="$1" out; shift; for _ in $(seq 1 150); do out="$("$@" 2>&1)"; [[ "$out" == *"$want"* ]] && break; sleep 0.2; done; echo "$out"; }
ready() { k rollout status "$1" --timeout=60s; }
get() { curl -sS -m 5 "$@"; }
PORT=$(grep -o '127.0.0.1:[0-9]*' "$DATA/k8s/kubeconfig" 2>/dev/null | cut -d: -f2)
api() { curl -sS -m 20 --cacert "$DATA/k8s/ca.crt" --cert "$DATA/k8s/client.crt" --key "$DATA/k8s/client.key" "https://127.0.0.1:$PORT$1" "${@:2}"; }

[ "$("$D" k8s status | head -1)" = off ] || { echo "There's a cluster already. This test would delete it: firdock k8s delete"; exit 1; }
T="$PWD/target/e2e-k8s"; rm -rf "$T"; mkdir -p "$T/home/.kube" "$T/app"
trap '"$D" k8s delete >/dev/null 2>&1; docker rm -f e2e-k8s-other >/dev/null 2>&1; docker rmi -f e2e-k8s:v1 >/dev/null 2>&1' EXIT

echo "== off"
check "nothing of it runs" "none" vm 'ls /data/k8s /run/firdock/k8s.sock /sys/fs/cgroup/k8s 2>/dev/null; ps | grep -v grep | grep k3s || echo none'
check "says what to do" "firdock k8s start" k get pods

echo "== start"
check "starts" "is ready" "$D" k8s start
PORT=$(grep -o '127.0.0.1:[0-9]*' "$DATA/k8s/kubeconfig" | cut -d: -f2)
check "the node is ready" " Ready " until_is " Ready " k get nodes
check "an empty cluster has no pods" "No resources found" k get pods -A
check "starting it again changes nothing" "is ready" "$D" k8s start

echo "== kubeconfig"
check "the API answers on localhost" "v1.3" api /version
check "but not to strangers" "401" curl -sk -o /dev/null -w '%{http_code}' "https://127.0.0.1:$PORT/version"
check "only this user can read the keys" "600 600 600 600" sh -c "stat -f %Lp '$DATA'/k8s/* | xargs"
printf '# mine\napiVersion: v1\nkind: Config\ncurrent-context: work\nclusters:\n  - name: work   # the office\n    cluster: {server: https://work}\ncontexts:\n  - name: work\n    context: {cluster: work, user: me}\nusers: []\n' > "$T/home/.kube/config"
cp "$T/home/.kube/config" "$T/before"
merge() { FIRDOCK_HOME="$DATA" HOME="$T/home" "$D" k8s kubeconfig "$@"; }
check "adds its context" "Added the context" merge --merge
check "and leaves the rest" "same" sh -c "diff '$T/before' '$T/home/.kube/config' | grep '^<' | grep -v 'users: \[\]' || echo same"
check "the current context stays" "current-context: work" cat "$T/home/.kube/config"
check "takes it out again" "same" sh -c "FIRDOCK_HOME='$DATA' HOME='$T/home' '$D' k8s kubeconfig --unmerge >/dev/null; cmp '$T/before' '$T/home/.kube/config' && echo same"

echo "== images and services"
printf 'FROM nginx:alpine\nRUN echo page-v1 > /usr/share/nginx/html/index.html && mkdir /usr/share/nginx/html/api && echo api-v1 > /usr/share/nginx/html/api/index.html\n' > "$T/app/Dockerfile"
docker build -q -t e2e-k8s:v1 "$T/app" >/dev/null
cat > "$T/app/app.yml" <<'YML'
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 2
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec: {terminationGracePeriodSeconds: 1, containers: [{name: web, image: "e2e-k8s:v1", ports: [{containerPort: 80}]}]}
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {type: LoadBalancer, selector: {app: web}, ports: [{name: http, port: 18090, targetPort: 80}]}
---
apiVersion: v1
kind: Service
metadata: {name: api}
spec: {type: NodePort, selector: {app: web}, ports: [{port: 80, nodePort: 30091}]}
---
apiVersion: v1
kind: Service
metadata: {name: outside}
spec: {type: ExternalName, externalName: example.com}
---
apiVersion: v1
kind: Service
metadata: {name: db}
spec: {clusterIP: None, selector: {app: db}, ports: [{name: pg, port: 5432}]}
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: db}
spec:
  serviceName: db
  selector: {matchLabels: {app: db}}
  template:
    metadata: {labels: {app: db}}
    spec: {terminationGracePeriodSeconds: 1, containers: [{name: db, image: "alpine:3.23", command: [sleep, "9999"], volumeMounts: [{name: data, mountPath: /data}]}]}
  volumeClaimTemplates: [{metadata: {name: data}, spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Gi}}}}]
---
apiVersion: v1
kind: Pod
metadata: {name: tool}
spec: {terminationGracePeriodSeconds: 1, containers: [{name: tool, image: "alpine:3.23", command: [sh, -c, "echo hello-log; while true; do echo udp-pong | nc -u -l -p 5353 -w 1; done"]}]}
---
apiVersion: v1
kind: Service
metadata: {name: udp, labels: {app: tool}}
spec: {type: NodePort, selector: {run: tool}, ports: [{protocol: UDP, port: 5353, nodePort: 30053}]}
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: web}
spec:
  rules:
  - host: e2e.localhost
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: web, port: {name: http}}}}, {path: /api, pathType: Prefix, backend: {service: {name: api, port: {number: 80}}}}]}
  - host: shop.k8s.firdock.local
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: web, port: {number: 18090}}}}]}
YML
cd "$T/app"
check "applies a file from this folder" "deployment.apps/web created" k apply -f app.yml
k label pod tool run=tool >/dev/null
check "a pod runs the image that was just built" "successfully rolled out" ready deployment/web
check "load balancer on localhost" "page-v1" until_is page-v1 get http://localhost:18090/
check "its address is known" "localhost" until_is localhost k get service web -o 'jsonpath={.status.loadBalancer.ingress[0].hostname}'
check "node port on localhost" "page-v1" until_is page-v1 get http://127.0.0.1:30091/
ready statefulset/db >/dev/null; k wait --for=condition=Ready pod/tool --timeout=60s >/dev/null
in_pod() { k exec tool -- "$@"; }
check "service by its short name" "page-v1" in_pod wget -qO- http://web:18090
check "service by its full name" "page-v1" in_pod wget -qO- http://api.default.svc.cluster.local
check "stateful pod by its name" "db-0.db.default.svc.cluster.local" in_pod nslookup db-0.db.default.svc.cluster.local
check "service that's outside" "example.com" in_pod nslookup outside.default.svc.cluster.local
check "unknown name" "NXDOMAIN" in_pod nslookup nobody.default.svc.cluster.local
check "the internet from a pod" "200 OK" in_pod wget -S -qO /dev/null http://example.com
check "the API from a pod" "401" sh -c "'$D' kubectl exec tool -- wget --no-check-certificate -qO- https://kubernetes.default/version 2>&1"
check "udp on localhost" "udp-pong" sh -c 'echo ping | nc -u -w 2 127.0.0.1 30053'
check "ingress on localhost" "page-v1" until_is page-v1 get -H 'Host: e2e.localhost' http://127.0.0.1/
check "ingress by path, on one connection" "page-v1 api-v1 page-v1" sh -c "curl -sS -m 5 -H 'Host: e2e.localhost' http://127.0.0.1/ http://127.0.0.1/api/ http://127.0.0.1/ | xargs"
VM_IP="$($D status | awk '{print $2}')"; "$D" ca > "$T/ca.pem"
https() { get --cacert "$T/ca.pem" --resolve "$1:443:$VM_IP" "https://$1/"; }
check "ingress over https" "page-v1" https shop.k8s.firdock.local
check "service over https" "page-v1" https web.default.k8s.firdock.local

echo "== kubectl"
check "logs" "hello-log" k logs tool
check "exit code of exec" "exit=7" sh -c "'$D' kubectl exec tool -- sh -c 'exit 7'; echo exit=\$?"
check "stdin of exec" "piped" sh -c "echo piped | '$D' kubectl exec -i tool -- cat"
check "port-forward" "page-v1" vm 'export KUBECONFIG=/run/firdock/kubeconfig KUBECACHEDIR=/run/kubectl; /data/k8s/bin/kubectl port-forward service/web 18091:18090 >/dev/null & p=$!; for i in $(seq 50); do wget -qO- http://127.0.0.1:18091 2>/dev/null && break; sleep 0.1; done; kill $p'
check "a big answer through localhost" "30000000" sh -c "'$D' kubectl exec tool -- sh -c 'head -c 30000000 /dev/zero' | wc -c"

echo "== docker"
check "docker ps leaves pods out" "0" sh -c 'docker ps -a --format "{{.Names}}" | grep -c k8s_'
check "unless they're asked for" "k8s_web_web" docker ps -f name=k8s_ --format '{{.Names}}'
docker run -d --name e2e-k8s-other alpine:3.23 sleep 99 >/dev/null
check "docker rm -f of everything spares them" "2/2" sh -c "docker rm -f \$(docker ps -aq) >/dev/null; docker container prune -f >/dev/null; '$D' kubectl get deployment web --no-headers"

echo "== volumes and restart"
k exec db-0 -- sh -c 'echo kept > /data/x; sync'
folder=$(k get pv -o 'jsonpath={.items[0].spec.local.path}')
"$D" stop >/dev/null; "$D" start >/dev/null
check "comes back with the VM" "page-v1" until_is page-v1 get http://localhost:18090/
check "and its volumes too" "kept" until_is kept k exec db-0 -- cat /data/x
k delete statefulset db >/dev/null; k delete pvc --all >/dev/null
check "a deleted claim frees its folder" "gone" until_is gone vm "[ -e $folder ] || echo gone"

echo "== helm"
helm() { docker run --rm --network host -v "$T:$T" -w "$T" -v "$T/kubeconfig:/root/.kube/config" alpine/helm:3 "$@"; }
vm 'cat /run/firdock/kubeconfig' > "$T/kubeconfig"
helm create demo >/dev/null
check "installs a chart and waits for it" "STATUS: deployed" helm install demo demo --set image.repository=nginx,image.tag=alpine,service.type=LoadBalancer,service.port=18092 --wait --timeout 90s
check "its service is on localhost" "Welcome to nginx" until_is "Welcome to nginx" get http://localhost:18092/
check "uninstalls it" "uninstalled" helm uninstall demo --wait

echo "== 30 pods"
begin=$(date +%s); k scale deployment web --replicas=30 >/dev/null
check "30 pods run" "successfully rolled out" ready deployment/web
echo "     after $(( $(date +%s) - begin )) s"
k delete -f app.yml --wait >/dev/null 2>&1
check "their ports are closed" "refused" sh -c 'sleep 1; nc -z 127.0.0.1 18090 || echo refused'

echo "== sleep"
"$D" stop >/dev/null; "$D" start >/dev/null
check "an empty cluster waits to be used" "asleep" "$D" k8s status
check "and starts for whoever does" "default" api /api/v1/namespaces/default

echo "== delete"
check "deletes everything" "Deleted" "$D" k8s delete
check "no process, file or container is left" "none" vm 'ls /data/k8s /run/firdock/k8s.sock 2>/dev/null; ps | grep -v grep | grep -E "k3s|k8s_" || echo none'
check "and no firewall rule or bridge" "none" vm 'iptables-save | grep -E "KUBE|CNI|10\.42"; ip link show cni0 2>/dev/null; grep k8s /proc/mounts; echo none'
check "docker still works" "fine" docker run --rm alpine:3.23 echo fine

echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
