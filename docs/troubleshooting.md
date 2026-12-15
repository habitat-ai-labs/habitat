# Troubleshooting

| Message | What to do |
| --- | --- |
| `agent ... not found` | Check `HABITAT_HOME`; the message says where Habitat looked. `habitat list` shows what is there |
| `QEMU not found` | Install QEMU and open a new terminal, or run with `--body host` |
| `the VM did not start` | Read `vm-qemu.log` and `vm-console.log` in the agent's folder; run `habitat bodies` |
| `inside the VM: ...` | A command could not run inside the VM; the agent sees this error and can adapt |
| A missing key, such as `OPENROUTER_API_KEY` | Set it in this terminal; variables are not kept between terminals |
| No mind | `habitat set NAME --mind provider/model` |
| `wrong passphrase or key` | Nothing changed on disk; try again with the right one |
| It is asleep | `habitat wake NAME` |
| `Blocked:` in `habitat status` | Do what it says (often `habitat mutate NAME --add-budget USD`), then `habitat wake NAME` |
| `its last run was cut off` | The process or machine stopped mid-run; the daemon runs it again, or `habitat run NAME` now |
| `made no progress for N minutes` | The daemon stopped a stuck run; see `habitat log NAME` and its `run.log`. It tries again later |
| `A daemon is already running for ...` | One daemon per Habitat home; `habitat service status` shows whether it is the service |
| A key is missing in `run.log` of a run the daemon started | Put it in `~/.habitat/env`, or `habitat service install --with-keys` from a terminal that has it |
| `no systemd for your user` | Run `habitat daemon --once` from cron every few minutes |
| `could not notify` | Check `habitat notify` and send a test with `habitat notify --test` |
| `Halted:` in `habitat status` | The model provider failed; the daemon tries again at the time shown, or `habitat run NAME` now |
| `past the budget ... its actions were not run` | `habitat mutate NAME --add-budget USD`, then `habitat wake NAME` |
| `the goal did not pass its checks` | Look at `habitat log NAME` and its workspace; `habitat wake NAME` gives it more tries, or change `verify` with `habitat set NAME --from FILE` |
| `no price for ...` | Set `price_in` and `price_out` in the definition (0 for a free local model) |
| `not allowed: ... permission` | Grant it with `habitat grant`, or run in a VM |

Still stuck? [Open an issue](https://github.com/habitat-ai-labs/habitat/issues)
with the command, its output and `habitat --version`.
