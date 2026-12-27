"""typed.py ROWSxCOLUMNS SECONDS LINE... -- CMD...: runs CMD in a terminal of that size, types the lines with that pause
after each, and prints on one line what appeared, with the exit code. "resize 50x120" and "^C" do what they say."""
import fcntl, os, pty, re, select, signal, struct, sys, termios, time

end = sys.argv.index("--")
size, pause, lines, cmd = sys.argv[1], float(sys.argv[2]), sys.argv[3:end], sys.argv[end + 1:]
pid, fd = pty.fork()
if pid == 0:
    os.execvp(cmd[0], cmd)


def resize(size):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", *map(int, size.split("x")), 0, 0))
    os.kill(pid, signal.SIGWINCH)


def read_for(sec):
    out, until = b"", time.time() + sec
    while time.time() < until:
        if select.select([fd], [], [], 0.05)[0]:
            try:
                out += os.read(fd, 65536)
            except OSError:
                break
    return out


resize(size)
out = read_for(pause * 2)
for line in lines:
    if line.startswith("resize "):
        resize(line[7:])
    else:
        os.write(fd, b"\x03" if line == "^C" else line.encode() + b"\n")
    out += read_for(pause)
text = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07\x1b]*(\x07|\x1b\\\\)", "", out.decode(errors="replace"))
# Only what the commands said, not what was typed.
said = re.findall(r"\b(?:tty|size|left)=[^$%\s\"]\S*(?: \d+)?", text)
for _ in range(100):
    done, status = os.waitpid(pid, os.WNOHANG)
    if done:
        print(" ".join(said), f"exit={os.waitstatus_to_exitcode(status)}")
        break
    time.sleep(0.05)
else:
    os.kill(pid, signal.SIGKILL)
    print(" ".join(said), "still running")
