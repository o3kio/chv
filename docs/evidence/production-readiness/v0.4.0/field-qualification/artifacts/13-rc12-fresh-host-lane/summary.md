# Fresh-host qualification: PASS

- candidate version: `0.4.0`
- candidate commit: `c4e588e4c9021d179d628480f852855a1ad644a7`
- previous release: `v0.3.0` (version `0.3.0`)
- quick-install ref: `c4e588e4c9021d179d628480f852855a1ad644a7` (release version `0.4.0-rc.12`)
- evidence: `/var/lib/chv/qual/ci-artifacts/fresh-host-47094636952`

## Environment (honest label)

Clean Ubuntu noble amd64 root filesystem and systemd inside a
debootstrap + systemd-nspawn container on the qualification runner.
It shares the **host kernel and network namespace**, has **no /dev/kvm**,
and is **not a bare-metal or cloud-VM host**.

## Artifact digests

```
candidate_tarball  6811c088153d36b223eb03d1d2fd26ca05dd7e46db63df1ec89e951b8aece60a  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
75afaada911a461807cb878e3db96853756e3e0944a7f303a360ed6bf7802c92   chv-controlplane_0.4.0_amd64.deb
ef24192e65a1b82ecd99ac536f6fc1c2c69e94153fb26cc11589266308012965   chv-monitor-agent_0.4.0_amd64.deb
d08553fda2537ffa70a1c00f6cea5c1f14673456eb587e8812e360d11390456d   chv-node_0.4.0_amd64.deb
85841e6f9a9536bec8bf0279a08fcc593a8c18fc7e29f9956577fd187fb361b3   chvctl_0.4.0_amd64.deb
quick_install_script 09dbe6917a14c6818ddcce7769020af893b2c656a739777c3500472885eee287  quick-install-c4e588e4c9021d179d628480f852855a1ad644a7.sh
```

## Legs

```
leg               status  rc  duration_s  log                                    evidence
install-tarball   pass    0   64          evidence/install-tarball-results.txt   evidence/install-tarball-results.txt
install-packages  pass    0   12          evidence/install-packages-results.txt  evidence/install-packages-results.txt
upgrade           pass    0   98          evidence/upgrade-results.txt           evidence/upgrade-results.txt
quick-install     pass    0   27          evidence/quick-install-results.txt     evidence/quick-install-results.txt
```
