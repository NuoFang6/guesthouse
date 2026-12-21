# Reporting a bug

In the app, choose Show Log in the menu and press Send Report. A failure's See Details button opens the same log. Pick the machine and the kind of problem, say what went wrong, and look at the list of what goes in. Nothing is sent until you press Send. If the app won't open, `guesthouse-report` does the same from a terminal. It's in the same folder as the app, which is `~/.local/lib/guesthouse/current` after `install.sh`:

```sh
~/.local/lib/guesthouse/current/guesthouse-report                     # asks before it sends
~/.local/lib/guesthouse/current/guesthouse-report --save-only         # only writes the file
~/.local/lib/guesthouse/current/guesthouse-report --machine NAME --kind crashed --no-guest-serial --no-guest-logs
```

A report holds the app's log, that machine's logs from its last runs and its settings (the app keeps a copy of each machine's last run, so a reboot doesn't lose them), what Guesthouse's checks say of this PC, its system, GPU and driver, the kernel's lines about GPUs and KVM if you may read them, and a recent crash's stack trace. It never holds a core file, a memory dump or a disk. From the guest it has its serial log and, while a Windows machine is running, what Windows says: Guesthouse's own guest logs, display events, the programs that crashed or stopped answering in the last week and the module each crashed in, the adapter and its driver, the build, and whether a crash dump was written, by name, time and size. You can leave either out. It also has the few answers to Guesthouse's own scripts that the app's log keeps. The fullest report comes with the machine running, after the problem has happened. Your user name, host name and home folder are taken out where they're found, but logs are free text, so read it first if that matters to you. It goes to me, it's read by me and my automation tools, and it's deleted after 30 days. Sending gives you an ID, and the app can open an issue filled in with it.

The Windows app has it too: Report a problem in its title bar. See Reporting a bug in `windows-host.md` for what a Windows report holds.

On a Mac it's Send Report in the same log window. A Mac report has the app's and its agent's logs, the machine's logs and settings, crash reports of Guesthouse's own programs (including `guesthouse-vmm`) from the last two weeks, and from a running Windows guest the same as above, asked of the guest's agent. A guest installed before the agent knew how to answer gives only its agent's own logs, and the report says so.

## If a Windows guest restarts into Recovery on Linux

Write down what prompted the restart, the time and time zone, and any error code or file name on the Recovery screen. Say whether you chose to turn the machine off or it went off by itself.

If the machine is off, you can save the available logs before another start replaces them. Replace `NAME` with the machine's name.

```sh
~/.local/lib/guesthouse/current/guesthouse-report --machine NAME --kind wont-start --save-only
```

This saves a local report without starting the machine or sending anything. It can include the guest's serial log even while the machine is off. Guesthouse can only ask Windows for events while the guest is running.

If you later start the machine from Off, say whether it reached the desktop and whether you changed anything in between.
