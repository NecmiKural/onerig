# The computer stays awake while onerig works

Design draft, 2026-12-27. Step 63, from
`docs/designs/inspirations/t3code.md` section 6. onerig is made to work while
the owner is away, and a laptop that goes to sleep stops the run without a
word.

## 1. What it does

While a run works, or a planner or lead answers in the chat, onerig asks the
system not to go to sleep for want of use. When the work ends, so does the
request. The screen may still turn off. The owner can still put the computer to
sleep on Windows and macOS, and closing the lid still does it everywhere.

| System | How |
|---|---|
| Windows | `SetThreadExecutionState` on the thread that works; Windows drops it with the thread |
| macOS | `caffeinate -i -w <onerig's pid>` |
| Linux | `systemd-inhibit --what=sleep … cat`, with `cat` reading a pipe from onerig |

## 2. The decisions

- **The request never outlives onerig**, also when onerig is killed:
  `caffeinate` watches the process, and `cat` ends when the pipe closes. No
  loop asks whether onerig is still there.
- **Two places take it:** the loop that walks a run (`Machine::drive`), so the
  check, the worktree commands and the moments between two jobs are covered, and
  one harness job (`HarnessRunner::run`), for the chat's own turns. They share
  one helper program.
- **Only the program asks.** `main` calls `awake::enable`; a test that drives a
  run starts no helper.
- **No setting.** The request lasts as long as the work, and every job has a
  time limit. T3 Code holds it 60 seconds longer to bridge two jobs; the run's
  own hold does that here.
- **No new dependency**: `windows-sys` was in the program already.

## 3. When it does not work

`onerig doctor` ends with a line when the computer cannot be kept awake:

- Linux without systemd, or over SSH, where systemd refuses the request.
- WSL: the request would reach Linux, not the Windows around it, and is refused
  too. Use the Windows program there, or set Windows not to sleep.

Not detected: a Windows laptop with Modern Standby on battery, where Windows
ends such requests a few minutes after its own sleep time.

## 4. Open

- A computer that waits for a message from the phone has no work, so it goes to
  sleep as usual and cannot be reached.
