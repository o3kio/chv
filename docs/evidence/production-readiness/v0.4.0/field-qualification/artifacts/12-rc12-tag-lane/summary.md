# Nightly KVM qualification: PASS

- root: `/var/lib/chv/qual`
- artifacts: `/var/lib/chv/qual/ci-artifacts/run-47094630524-full`
- candidate: `c4e588e4c9021d179d628480f852855a1ad644a7`

```
scenario        status  rc  duration_s  log                      evidence
m4.3-lifecycle  pass    0   452         logs/m4.3-lifecycle.log  m4.3-artifacts
m4.4-network    pass    0   381         logs/m4.4-network.log    m4.4-artifacts
m4.5-storage    pass    0   606         logs/m4.5-storage.log    m4.5-artifacts
m4.6-migration  pass    0   157         logs/m4.6-migration.log  m4.6-artifacts
m4.7-faults     pass    0   338         logs/m4.7-faults.log     m4.7-artifacts
m4.8-perf-soak  pass    0   767         logs/m4.8-perf-soak.log  m4.8-artifacts
```
