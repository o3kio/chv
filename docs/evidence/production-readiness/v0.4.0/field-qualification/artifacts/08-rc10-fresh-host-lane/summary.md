# Fresh-host qualification: PASS

- candidate version: `0.4.0`
- candidate commit: `2ed17803b02125c2be94ba02d0e0c4c3de0f1b48`
- previous release: `v0.3.0` (version `0.3.0`)
- quick-install ref: `2ed17803b02125c2be94ba02d0e0c4c3de0f1b48` (release version `0.4.0-rc.10`)
- evidence: `/var/lib/chv/qual/ci-artifacts/fresh-host-46622413438`

## Environment (honest label)

Clean Ubuntu noble amd64 root filesystem and systemd inside a
debootstrap + systemd-nspawn container on the qualification runner.
It shares the **host kernel and network namespace**, has **no /dev/kvm**,
and is **not a bare-metal or cloud-VM host**.

## Artifact digests

```
candidate_tarball  2f68fdde03d0c14fdf1e8c1a96e6864fd34fcb21efcc506482eeeca1e1d64f7d  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
bc0c824572257dc65b147caac9aea7e782f7867439e9d9c0b5df9a53730113d5   chv-controlplane_0.4.0_amd64.deb
c28273ed557f83b99ffbe07bafb10db5019993cb927875fcc5f32aef7c925f55   chv-monitor-agent_0.4.0_amd64.deb
2c96fe0676e4c19e29a717efce35b97866ea66a491f466d6008afc55e8d5d431   chv-node_0.4.0_amd64.deb
67a47b26537cbfc6015aa103bb9bddae873a9cf54104fe97a2d2abf39dee6fb3   chvctl_0.4.0_amd64.deb
quick_install_script 09dbe6917a14c6818ddcce7769020af893b2c656a739777c3500472885eee287  quick-install-2ed17803b02125c2be94ba02d0e0c4c3de0f1b48.sh
```

## Legs

```
leg               status  rc  duration_s  log                                    evidence
install-tarball   pass    0   70          evidence/install-tarball-results.txt   evidence/install-tarball-results.txt
install-packages  pass    0   12          evidence/install-packages-results.txt  evidence/install-packages-results.txt
upgrade           pass    0   92          evidence/upgrade-results.txt           evidence/upgrade-results.txt
quick-install     pass    0   33          evidence/quick-install-results.txt     evidence/quick-install-results.txt
```
