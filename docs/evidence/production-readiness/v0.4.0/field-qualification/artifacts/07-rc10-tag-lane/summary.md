# Nightly KVM qualification: PASS

- root: `/var/lib/chv/qual`
- artifacts: `/var/lib/chv/qual/ci-artifacts/run-46612877066-full`
- candidate: `2ed17803b02125c2be94ba02d0e0c4c3de0f1b48`

```
scenario        status  rc  duration_s  log                      evidence
m4.3-lifecycle  pass    0   451         logs/m4.3-lifecycle.log  m4.3-artifacts
m4.4-network    pass    0   385         logs/m4.4-network.log    m4.4-artifacts
m4.5-storage    pass    0   617         logs/m4.5-storage.log    m4.5-artifacts
m4.6-migration  pass    0   161         logs/m4.6-migration.log  m4.6-artifacts
m4.7-faults     pass    0   367         logs/m4.7-faults.log     m4.7-artifacts
m4.8-perf-soak  pass    0   777         logs/m4.8-perf-soak.log  m4.8-artifacts
```
