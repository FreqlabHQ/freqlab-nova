#define NOMINMAX 1
#define WINDOWS_LEAN_AND_MEAN 1

/*
    the windows helper
    
    provides services for all plugin instances regarding Windows
    - global timer object
    - dispatch to UI thread
 
*/

#include <windows.h>
#include "osutil.h"
#include <tchar.h>
#include <filesystem>
#include <algorithm>
#include <mutex>
#include <vector>
#include "fs.h"

#include <fmt/xchar.h>
#include "osutil_windows.h"

#ifdef CLAP_WRAPPER_BUILD_FOR_VST3
// for VST3 we need to moduleinit callbacks and ghInst
#include "public.sdk/source/main/moduleinit.h"
// from dllmain.cpp of the VST3 SDK
extern HINSTANCE ghInst;
#endif

#ifdef CLAP_WRAPPER_BUILD_FOR_AAX
// for AAX we need the ghInst
extern HINSTANCE ghInst;
#endif

namespace os
{

class WindowsHelper
{
 public:
  void init();
  void terminate();
  void attach(IPlugObject *plugobject);
  void detach(IPlugObject *plugobject);

 private:
  void executeDefered();
  static LRESULT Wndproc(HWND hwnd, UINT msg, WPARAM wParam, LPARAM lParam);
  HWND _msgWin = 0;
  UINT_PTR _timer = 0;
  std::vector<IPlugObject *> _plugs;
  // [Freqlab Nova] Guards _plugs, held across an idle pass as on Linux: hosts create and destroy
  // instances on threads other than the one the idle runs on, and detach() is followed by the
  // instance's destruction, so it waits out an idle already in flight. Recursive because an
  // instance's idle can reach attach() or detach() on the same thread; a detach() during a pass
  // clears the slot, and the pass compacts the list once the outermost one ends. Lock order is
  // helper-then-plug-object: onIdle() only try_locks the instance's own lock.
  std::recursive_mutex _plugsLock;
  int _idlePasses = 0;
} gWindowsHelper;

void init()
{
  gWindowsHelper.init();
}
void terminate()
{
  gWindowsHelper.terminate();
}

#ifdef CLAP_WRAPPER_BUILD_FOR_VST3
static Steinberg::ModuleInitializer createMessageWindow([] { os::init(); });
static Steinberg::ModuleTerminator dropMessageWindow([] { os::terminate(); });
#endif

fs::path getPluginPath()
{
  HMODULE selfmodule;
  if (GetModuleHandleExW(
          GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
          (LPCWSTR)getPluginPath, &selfmodule))
  {
    return os::getModulePath(selfmodule);
  }
  return {};
}

std::string getParentFolderName()
{
  fs::path n = getPluginPath();
  if (n.has_parent_path())
  {
    auto p = n.parent_path();
    if (p.has_filename())
    {
      return p.filename().u8string();
    }
  }

  return std::string();
}

std::string getBinaryName()
{
  fs::path n = getPluginPath();
  if (n.has_filename())
  {
    return n.stem().u8string();
  }
  return std::string();
}

LRESULT WindowsHelper::Wndproc(HWND hwnd, UINT msg, WPARAM wParam, LPARAM lParam)
{
  switch (msg)
  {
    case WM_USER + 1:
      return 1;
      break;
    case WM_TIMER:
      gWindowsHelper.executeDefered();
      return 1;
      break;
    default:
      return ::DefWindowProc(hwnd, msg, wParam, lParam);
  }
}

static std::wstring helperClassName(HINSTANCE hinst)
{
  return fmt::format(L"clapwrapper{}", (void *)hinst);
}

void WindowsHelper::init()
{
  auto className = helperClassName(ghInst);
  WNDCLASSEXW wc;
  memset(&wc, 0, sizeof(wc));
  wc.cbSize = sizeof(wc);
  wc.hInstance = ghInst;
  wc.lpfnWndProc = (WNDPROC)&Wndproc;
  wc.lpszClassName = className.c_str();
  RegisterClassExW(&wc);

  _msgWin = CreateWindowExW(0, className.c_str(), NULL, 0, 0, 0, 0, 0, HWND_MESSAGE, 0, 0, 0);
  SetWindowLongW(_msgWin, GWLP_WNDPROC, (LONG_PTR)&Wndproc);
  _timer = SetTimer(_msgWin, 0, 20, NULL);
}

void WindowsHelper::terminate()
{
  KillTimer(_msgWin, _timer);
  DestroyWindow(_msgWin);
  UnregisterClassW(helperClassName(ghInst).c_str(), ghInst);
}

void WindowsHelper::executeDefered()
{
  // [Freqlab Nova] \see _plugsLock
  std::lock_guard<std::recursive_mutex> guard(_plugsLock);
  ++_idlePasses;
  for (size_t i = 0; i < _plugs.size(); ++i)
  {
    if (auto *p = _plugs[i]) p->onIdle();
  }
  if (--_idlePasses == 0) _plugs.erase(std::remove(_plugs.begin(), _plugs.end(), nullptr), _plugs.end());
}

void WindowsHelper::attach(IPlugObject *plugobject)
{
  std::lock_guard<std::recursive_mutex> guard(_plugsLock);
  _plugs.push_back(plugobject);
}

void WindowsHelper::detach(IPlugObject *plugobject)
{
  std::lock_guard<std::recursive_mutex> guard(_plugsLock);
  if (_idlePasses > 0)
    std::replace(_plugs.begin(), _plugs.end(), plugobject, static_cast<IPlugObject *>(nullptr));
  else
    _plugs.erase(std::remove(_plugs.begin(), _plugs.end(), plugobject), _plugs.end());
}

// [UI Thread]
void attach(IPlugObject *plugobject)
{
  gWindowsHelper.attach(plugobject);
}

// [UI Thread]
void detach(IPlugObject *plugobject)
{
  gWindowsHelper.detach(plugobject);
}

uint64_t getTickInMS()
{
  return GetTickCount64();
}
}  // namespace os
