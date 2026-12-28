# ansible-fixture

The target for `paws ci --toolchain ansible`: a `uv`-managed Ansible control
repo, in miniature. It has the four things the pipeline keys off — a
`pyproject.toml` pinning `ansible` and `ansible-lint`, a
`requirements.yml` naming a collection that is *not* bundled with
`ansible-core`, a `playbooks/` directory, and a role under `roles/` — so a
run exercises the galaxy install, the lint, and one `--syntax-check` per
playbook.

The `ansible.posix.synchronize` task is `when: false` and never executes;
it exists so the playbook only resolves when that collection is installed.

The collection comes from PyPI, bundled in the full `ansible` package, so an
outage at galaxy.ansible.com can't fail CI. The galaxy step still runs, but
finds the collection already installed: this fixture does not prove that a
download from Galaxy works. That the step runs before anything resolves a
module name is covered by a unit test in `crates/paws-ansible`.
