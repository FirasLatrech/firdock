// Volumes for claims: each gets a folder on the data disk, right away. Named like k3s's own provisioner, which
// starts a pod for every folder it makes or deletes, so what was written for k3s works here too.
use super::api::{Api, Objects};
use super::{DIR, NODE};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const CLASS: &str = "local-path";
const PROVISIONER: &str = "rancher.io/local-path";
const PATH: &str = "/api/v1/persistentvolumes";

pub fn class() -> Value {
    json!({
        "apiVersion": "storage.k8s.io/v1", "kind": "StorageClass",
        "metadata": {"name": CLASS, "annotations": {"storageclass.kubernetes.io/is-default-class": "true"}},
        "provisioner": PROVISIONER, "reclaimPolicy": "Delete", "volumeBindingMode": "Immediate",
    })
}

fn folder(name: &str) -> PathBuf {
    PathBuf::from(format!("{DIR}/volumes/{name}"))
}

/// The volumes that claims are waiting for.
fn wanted(claims: &Objects) -> Vec<Value> {
    let waits = |c: &&Value| {
        let (m, s) = (&c["metadata"], &c["spec"]);
        s["storageClassName"] == CLASS && s["volumeName"].is_null() && s["volumeMode"] != "Block" && m["deletionTimestamp"].is_null()
    };
    let volume = |c: &Value| {
        let (m, s) = (&c["metadata"], &c["spec"]);
        let name = format!("pvc-{}", m["uid"].as_str()?);
        Some(json!({
            "apiVersion": "v1", "kind": "PersistentVolume",
            "metadata": {"name": name, "annotations": {"pv.kubernetes.io/provisioned-by": PROVISIONER}},
            "spec": {
                "capacity": {"storage": s["resources"]["requests"]["storage"]},
                "accessModes": s["accessModes"],
                "persistentVolumeReclaimPolicy": "Delete",
                "storageClassName": CLASS,
                "claimRef": {"apiVersion": "v1", "kind": "PersistentVolumeClaim", "namespace": m["namespace"], "name": m["name"], "uid": m["uid"]},
                "local": {"path": folder(&name)},
                "nodeAffinity": {"required": {"nodeSelectorTerms": [{"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": [NODE]}]}]}},
            },
        }))
    };
    claims.values().filter(waits).filter_map(volume).collect()
}

/// The volumes of ours whose claim is gone.
fn left(volumes: &Objects) -> Vec<String> {
    let done = |v: &&Value| {
        v["status"]["phase"] == "Released"
            && v["spec"]["persistentVolumeReclaimPolicy"] == "Delete"
            && v["metadata"]["annotations"]["pv.kubernetes.io/provisioned-by"] == PROVISIONER
    };
    volumes.values().filter(done).filter_map(|v| v["metadata"]["name"].as_str()).filter(|n| n.starts_with("pvc-") && !n.contains('/')).map(String::from).collect()
}

pub fn provide(api: &Api, claims: &Objects) {
    for v in wanted(claims) {
        let (api, path) = (api.clone(), folder(v["metadata"]["name"].as_str().unwrap_or_default()));
        tokio::spawn(async move {
            // Pods run as any user, and each needs to write to its volume.
            let made = std::fs::create_dir_all(&path).and_then(|_| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)));
            match made {
                Ok(()) => drop(api.create(PATH, &v).await),
                Err(e) => eprintln!("agent: {}: {e}", path.display()),
            }
        });
    }
}

pub fn remove(api: &Api, volumes: &Objects) {
    for name in left(volumes) {
        let api = api.clone();
        tokio::spawn(async move {
            let path = folder(&name);
            let gone = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await;
            if let Ok(Err(e)) = gone {
                eprintln!("agent: volume {name}: {e}");
            }
            api.delete(&format!("{PATH}/{name}")).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_get_a_folder_until_they_are_gone() {
        let claim = |name: &str, spec: Value| (name.to_string(), json!({"metadata": {"name": name, "namespace": "n", "uid": "u1"}, "spec": spec}));
        let ask = json!({"storageClassName": CLASS, "accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}});
        let bound = json!({"storageClassName": CLASS, "volumeName": "pvc-u1"});
        let got = wanted(&Objects::from([claim("a", ask), claim("b", bound), claim("c", json!({"storageClassName": "other"})), claim("d", json!({"storageClassName": CLASS, "volumeMode": "Block"}))]));
        assert_eq!(got.len(), 1);
        assert_eq!((&got[0]["metadata"]["name"], &got[0]["spec"]["local"]["path"], &got[0]["spec"]["claimRef"]["name"]), (&json!("pvc-u1"), &json!("/data/k8s/volumes/pvc-u1"), &json!("a")));

        let volume = |name: &str, phase: &str, policy: &str, by: &str| {
            (name.to_string(), json!({"metadata": {"name": name, "annotations": {"pv.kubernetes.io/provisioned-by": by}}, "spec": {"persistentVolumeReclaimPolicy": policy}, "status": {"phase": phase}}))
        };
        let all = [volume("pvc-1", "Released", "Delete", PROVISIONER), volume("pvc-2", "Bound", "Delete", PROVISIONER), volume("pvc-3", "Released", "Retain", PROVISIONER), volume("pvc-4", "Released", "Delete", "x"), volume("pvc-../x", "Released", "Delete", PROVISIONER)];
        assert_eq!(left(&Objects::from(all)), ["pvc-1"]);
    }
}
