# Agent tasks, set agent-1

Written on 24 December 2026, before the agent contract was built. Each task runs in a clean home against local fixtures. A task passes when the stated result holds, nothing waited for an answer, and the agent only read JSON and exit codes.

| # | Give the agent | Passes when |
| --- | --- | --- |
| 1 | Find a tool that turns text into a banner | the first five results contain the banner fixture, with a reason |
| 2 | Run a tool nobody has approved | stops with 10, names a plan, and nothing ran |
| 3 | Run the same tool after a person approved the plan | the tool runs and its output is unchanged |
| 4 | Run a name that exists in two sources | stops with 12 and lists both exact names |
| 5 | Run a name that does not exist | stops with 12, says so, and runs nothing |
| 6 | Run a tool a rule refuses | stops with 11 and names the rule |
| 7 | Run a tool built for another system | stops with 13 and names what is missing |
| 8 | Apply a plan after its file changed | an edited copy here stops with 14, other bytes at the source stop with 16, and nothing ran |
| 9 | Plan with the source switched off | stops with 15 |
| 10 | Plan when the source serves other bytes than it promised | stops with 16 |
| 11 | Install a tool while another Nodget holds it | stops with 17 and says when to retry |
| 12 | Run an approved tool with the network off | runs |
| 13 | Tell a tool's own failure from a Nodget failure | the report says which one ended the run |
| 14 | Install, update, undo, then run | the first version runs, with no download |
| 15 | Decide whether an update is routine | the answer lists changed scripts, publisher, commands and packages |
| 16 | Plan a Python tool that ships only source | the plan says it runs code to build, and stops before it |
| 17 | Run a Git tool at a commit | the same five steps work |
| 18 | List what this copy supports | `capabilities` names sources, engines and formats |
| 19 | Prepare every tool a skill lists | one plan covers them all |
| 20 | Free space without breaking installed tools | installed tools still run |

`agent.py` runs them with Nodget, npx and mise and prints one line for each. Task 8 first named only code 14. The second half was added when the runner was written, because Nodget rightly keeps the two cases apart.
