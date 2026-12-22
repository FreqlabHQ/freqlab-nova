// [Freqlab Nova] Smoke test for the clap-wrapper standalone app: it launches, creates the
// plugin and its window, and is still running a few seconds later (a crash, a failed
// plugin load or an assertion at startup ends it sooner). The test then asks it to quit.
// A CI machine may have no audio device, and the standalone keeps running without one.
//
// [Freqlab Nova] Then (macOS and Linux) the launch flags and processing without a device:
// started with --no-audio, a rate, period, tempo, time signature and --report-param, it
// must report, about a second in, blocks processed at that rate and period and the
// transport it plays the plugin, and a plugin with a "Host Tempo" output (Nova Latency
// Probe) reports the --tempo it received. --dpi-scale and --midi-input are given too
// (parsed; the port doesn't exist, so none opens).
#include <chrono>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#if defined(_WIN32)
#include <windows.h>
#else
#include <signal.h>
#include <spawn.h>
#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>
extern char **environ;
#endif

static constexpr int kAliveSeconds = 4;

#if !defined(_WIN32)
// Ends the child: asks, then insists.
static void stop(pid_t pid)
{
  kill(pid, SIGTERM);
  int status = 0;
  bool reaped = false;
  for (int i = 0; i < 50 && !(reaped = waitpid(pid, &status, WNOHANG) == pid); ++i)
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  if (!reaped)
  {
    kill(pid, SIGKILL);
    waitpid(pid, &status, 0);
  }
}

// --no-audio with launch flags: what the standalone prints on stdout.
static bool checkNoAudioDevice(const std::string &path)
{
  int out[2];
  if (pipe(out) != 0) return false;
  posix_spawn_file_actions_t actions;
  posix_spawn_file_actions_init(&actions);
  posix_spawn_file_actions_adddup2(&actions, out[1], STDOUT_FILENO);
  posix_spawn_file_actions_addclose(&actions, out[0]);
  std::vector<std::string> args = {path,        "--no-audio",     "--sample-rate", "44100",
                                   "--period-size", "128",         "--tempo",       "90",
                                   "--timesig",   "3/4",            "--dpi-scale",   "1.5",
                                   "--midi-input", "Nova Test Port", "--report-param", "Host Tempo"};
  std::vector<char *> child;
  for (auto &arg : args) child.push_back(arg.data());
  child.push_back(nullptr);
  pid_t pid = 0;
  const bool spawned = posix_spawn(&pid, path.c_str(), &actions, nullptr, child.data(), environ) == 0;
  posix_spawn_file_actions_destroy(&actions);
  close(out[1]);
  if (!spawned)
  {
    close(out[0]);
    std::fprintf(stderr, "FAIL: cannot start %s --no-audio\n", path.c_str());
    return false;
  }
  fcntl(out[0], F_SETFL, O_NONBLOCK);
  std::string text;
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
  while (std::chrono::steady_clock::now() < deadline && text.find("blocks processed") == std::string::npos)
  {
    char buffer[512];
    const auto n = read(out[0], buffer, sizeof(buffer));
    if (n > 0) text.append(buffer, (size_t)n);
    int status = 0;
    if (waitpid(pid, &status, WNOHANG) == pid)
    {
      std::fprintf(stderr, "FAIL: the standalone exited with --no-audio\n%s", text.c_str());
      close(out[0]);
      return false;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(50));
  }
  stop(pid);
  close(out[0]);
  std::printf("%s", text.c_str());
  auto has = [&](const char *line) { return text.find(line) != std::string::npos; };
  if (!has("blocks processed at 44100 Hz, 128 frames a block"))
  {
    std::fprintf(stderr, "FAIL: --no-audio did not process at the --sample-rate and --period-size\n");
    return false;
  }
  if (!has("transport: 90 bpm 3/4 playing"))
  {
    std::fprintf(stderr, "FAIL: --tempo/--timesig did not reach the transport\n");
    return false;
  }
  std::printf("PASS: --no-audio processes blocks at the launch rate and period; the transport "
              "takes --tempo and --timesig\n");
  // A plugin with a "Host Tempo" output (Nova Latency Probe) shows what it received.
  if (has("parameter \"Host Tempo\" = 90"))
    std::printf("PASS: the plugin received the standalone's transport (tempo 90)\n");
  else if (has("parameter \"Host Tempo\" not found"))
    std::printf("SKIP: no \"Host Tempo\" output; the plugin's receipt of the transport not tested\n");
  else
  {
    std::fprintf(stderr, "FAIL: the plugin did not report the standalone's tempo\n");
    return false;
  }
  return true;
}
#endif

int main(int argc, char **argv)
{
  if (argc != 2)
  {
    std::fprintf(stderr, "usage: standalone_smoke <app bundle or executable>\n");
    return 2;
  }
  std::string path = argv[1];
#if defined(__APPLE__)
  // An .app bundle runs its executable, named after the bundle.
  if (path.size() > 4 && path.compare(path.size() - 4, 4, ".app") == 0)
  {
    auto slash = path.find_last_of('/');
    auto name = path.substr(slash == std::string::npos ? 0 : slash + 1);
    name.resize(name.size() - 4);
    path += "/Contents/MacOS/" + name;
  }
#endif

#if defined(_WIN32)
  STARTUPINFOA startup{};
  startup.cb = sizeof(startup);
  PROCESS_INFORMATION process{};
  std::string command = "\"" + path + "\"";
  if (!CreateProcessA(nullptr, command.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup,
                      &process))
  {
    std::fprintf(stderr, "FAIL: cannot start %s (%lu)\n", path.c_str(), GetLastError());
    return 1;
  }
  const DWORD waited = WaitForSingleObject(process.hProcess, kAliveSeconds * 1000);
  if (waited != WAIT_TIMEOUT)
  {
    DWORD code = 0;
    GetExitCodeProcess(process.hProcess, &code);
    std::fprintf(stderr, "FAIL: the standalone exited at startup with %lu\n", code);
    return 1;
  }
  TerminateProcess(process.hProcess, 0);
  WaitForSingleObject(process.hProcess, 5000);
  CloseHandle(process.hThread);
  CloseHandle(process.hProcess);
#else
  pid_t pid = 0;
  char *child[] = {path.data(), nullptr};
  if (posix_spawn(&pid, path.c_str(), nullptr, nullptr, child, environ) != 0)
  {
    std::fprintf(stderr, "FAIL: cannot start %s\n", path.c_str());
    return 1;
  }
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(kAliveSeconds);
  while (std::chrono::steady_clock::now() < deadline)
  {
    int status = 0;
    if (waitpid(pid, &status, WNOHANG) == pid)
    {
      if (WIFSIGNALED(status))
        std::fprintf(stderr, "FAIL: the standalone died at startup with signal %d\n", WTERMSIG(status));
      else
        std::fprintf(stderr, "FAIL: the standalone exited at startup with %d\n", WEXITSTATUS(status));
      return 1;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  }
  stop(pid);
#endif
  std::printf("PASS: the standalone started and ran for %d seconds\n", kAliveSeconds);
#if !defined(_WIN32)
  if (!checkNoAudioDevice(path)) return 1;
#endif
  return 0;
}
