#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <memory>

#include "standalone_details.h"
#include "standalone_host.h"
#include "standalone_window_hints.h"
#include "entry.h"

namespace freeaudio::clap_wrapper::standalone
{

static std::unique_ptr<StandaloneHost> standaloneHost;
std::shared_ptr<Clap::Plugin> plugin;
const clap_plugin_entry *entry{nullptr};

// what mainPrepare found: whether it has run, and the entry's plugin factory
static bool prepared{false};
static const clap_plugin_factory *factory{nullptr};

bool mainPrepare(const clap_plugin_entry *ee, const std::string &clapId, uint32_t clapIndex, int argc,
                 char **argv)
{
  if (prepared) return factory != nullptr;
  prepared = true;

  entry = ee;
  LOGINFO("Standalone starting : {}", argv[0]);

  LOGINFO("CLAP Version : {}.{}.{}", entry->clap_version.major, entry->clap_version.major,
          entry->clap_version.revision);

  entry->init(argv[0]);

  factory = static_cast<const clap_plugin_factory *>(entry->get_factory(CLAP_PLUGIN_FACTORY_ID));
  if (!factory)
  {
    LOGINFO("[ERROR] entry->get_factory return nullptr");
    return false;
  }

  if (!standaloneHost)
  {
    standaloneHost = std::make_unique<StandaloneHost>();
  }

  {
    std::vector<std::string> warnings;
    standaloneHost->setLaunchOptions(parseLaunchOptions(argc, argv, warnings));
    for (const auto &warning : warnings)
    {
      LOGINFO("[WARNING] {}", warning);
      fprintf(stderr, "%s\n", warning.c_str());
    }
  }

  // before the plugin exists, so its init() can already save the audio and midi setup
  std::string pluginId{clapId};
  if (pluginId.empty() && clapIndex < factory->get_plugin_count(factory))
  {
    auto desc = factory->get_plugin_descriptor(factory, clapIndex);
    if (desc && desc->id) pluginId = desc->id;
  }
  standaloneHost->resolveStandaloneSettings(entry, factory, pluginId);
  // and the settings in it, so that what init() changes through the standalone features is
  // saved over the setup the user saved, not over an empty one
  standaloneHost->loadStandaloneSettings();

  // what the window shows until the plugin's gui is there, and the appearance it is drawn in,
  // which counts as the plugin's: the window follows it, as the settings screen does
  readPluginWindowHints(entry, factory, pluginId);
  if (windowHints().hasAppearance &&
      !standaloneHost->setScreenAppearance(windowHints().appearance, true))
    LOGINFO("[WARNING] The plugin's window appearance hint {} is not one this standalone has; ignored",
            windowHints().appearance);

  return true;
}

std::shared_ptr<Clap::Plugin> mainCreatePlugin(const clap_plugin_entry *ee, const std::string &clapId,
                                               uint32_t clapIndex, int argc, char **argv)
{
  if (!mainPrepare(ee, clapId, clapIndex, argc, argv)) return nullptr;
  auto *fac{factory};

  if (clapId.empty())
  {
    LOGINFO("Loading CLAP by index {}", clapIndex);
    plugin = Clap::Plugin::createInstance(fac, clapIndex, standaloneHost.get());
  }
  else
  {
    LOGINFO("Loading CLAP by id '{}'", clapId);
    plugin = Clap::Plugin::createInstance(fac, clapId, standaloneHost.get());
  }

  if (!plugin)
  {
    LOGINFO("[ERROR] Unable to create plugin");
    return nullptr;
  }

  standaloneHost->setPlugin(plugin);

  plugin->initialize();

  if (standaloneHost->settingsFolder.has_value())
  {
    auto loadPath = *standaloneHost->settingsFolder;

    try
    {
      fs::create_directories(loadPath);
      standaloneHost->saveStandaloneAndPluginSettings(loadPath, "defaults.clapwrapper");
    }
    catch (const fs::filesystem_error &e)
    {
      // Oh well - whatcha gonna do?
    }

    // the last session's state, unless the plugin asked from init() for a fresh start
    try
    {
      if (standaloneHost->statePersistence() == CLAP_WRAPPER_STANDALONE_STATE_PERSIST_SESSION &&
          fs::exists(loadPath / "settings.clapwrapper"))
      {
        standaloneHost->tryLoadStandaloneAndPluginSettings(loadPath, "settings.clapwrapper");
      }
    }
    catch (const fs::filesystem_error &e)
    {
      // Oh well - whatcha gonna do?
    }
  }

  return plugin;
}

void mainStartAudio()
{
  // audio first: startAudioThread() is what applies the saved settings, and the midi ports
  // opened before it were the defaults' - every input and no output - on every launch
  if (standaloneHost->launch.noAudio)
    standaloneHost->startNoDeviceAudio();
  else
    standaloneHost->startAudioThread();
  standaloneHost->startMIDIThread();
  standaloneHost->applyLaunchOptions();
}

std::shared_ptr<Clap::Plugin> getMainPlugin()
{
  return plugin;
}

bool mainListAudioDevices(int argc, const char *const *argv)
{
  bool asked{false};
  for (int i = 1; i < argc && argv && argv[i]; ++i)
    asked = asked || !strcmp(argv[i], "--list-audio-devices");
  if (!asked) return false;

  auto join = [](const std::vector<std::string> &items)
  {
    std::string res;
    for (const auto &item : items) res += (res.empty() ? "" : ", ") + item;
    return res;
  };

  const auto apis{audioApis()};
  for (size_t a = 0; a < apis.size(); ++a)
  {
    printf("audio api %s (%s)%s\n", apis[a].id.c_str(), apis[a].name.c_str(),
           a == 0 ? ", the default" : "");

    auto backend{createAudioBackend(apis[a].id)};
    if (!backend) continue;

    const auto defaultIn{backend->defaultInputDevice()};
    const auto defaultOut{backend->defaultOutputDevice()};
    for (const auto &d : backend->devices())
    {
      std::vector<std::string> rates, flags, inNames, outNames;
      for (auto r : d.sampleRates) rates.push_back(std::to_string(r));
      for (uint32_t ch = 0; ch < d.inputChannels; ++ch) inNames.push_back(channelName(d, true, ch));
      for (uint32_t ch = 0; ch < d.outputChannels; ++ch) outNames.push_back(channelName(d, false, ch));
      if (d.id == defaultIn) flags.emplace_back("default input");
      if (d.id == defaultOut) flags.emplace_back("default output");
      if (d.isMicrophone) flags.emplace_back("microphone");
      if (d.isBluetooth) flags.emplace_back("bluetooth");
      if (d.isInterface) flags.emplace_back("interface");
      if (!d.sampleRateSettable) flags.emplace_back("rate not settable");

      printf("  \"%s\"\n", d.name.c_str());
      printf("    id: %s\n", d.id.c_str());
      printf("    legacy name: %s\n", d.legacyName.c_str());
      printf("    inputs: %u%s%s\n", d.inputChannels, d.inputChannels ? " - " : "",
             join(inNames).c_str());
      printf("    outputs: %u%s%s\n", d.outputChannels, d.outputChannels ? " - " : "",
             join(outNames).c_str());
      printf("    rates: %s (now %u)\n", join(rates).c_str(), d.currentSampleRate);
      printf("    buffer: %u to %u frames\n", d.minBufferFrames, d.maxBufferFrames);
      printf("    clock domain: %u\n", d.clockDomain);
      if (!flags.empty()) printf("    %s\n", join(flags).c_str());
    }
  }

  if (auto midi{createMidiBackend()})
  {
    printf("midi api %s\n", midi->apiId().c_str());
    for (bool input : {true, false})
    {
      for (const auto &port : input ? midi->inputs() : midi->outputs())
      {
        printf("  %s \"%s\"\n    id: %s\n    legacy name: %s\n", input ? "input" : "output",
               port.name.c_str(), port.id.c_str(), port.legacyName.c_str());
      }
    }
  }

  fflush(stdout);
  return true;
}

namespace
{
// the build's schemes, lowercase and separated by commas
const std::string urlSchemes{
#ifdef CLAP_WRAPPER_STANDALONE_URL_SCHEMES
    CLAP_WRAPPER_STANDALONE_URL_SCHEMES
#endif
};
}  // namespace

bool opensUrls()
{
  return !urlSchemes.empty();
}

bool isOwnUrl(const std::string &url)
{
  // the scheme, up to the first colon: a letter, then letters, digits, '+', '-' or '.'
  const auto colon{url.find(':')};
  if (colon == std::string::npos || colon == 0 || !isalpha((unsigned char)url[0])) return false;
  std::string scheme;
  for (size_t i = 0; i < colon; ++i)
  {
    const auto c{(unsigned char)url[i]};
    if (!isalnum(c) && c != '+' && c != '-' && c != '.') return false;
    scheme += (char)tolower(c);
  }

  size_t from{0};
  while (from <= urlSchemes.size())
  {
    auto to{urlSchemes.find(',', from)};
    if (to == std::string::npos) to = urlSchemes.size();
    if (urlSchemes.compare(from, to - from, scheme) == 0) return true;
    from = to + 1;
  }
  return false;
}

std::vector<std::string> ownUrlsInArgs(int argc, const char *const *argv)
{
  std::vector<std::string> urls;
  for (int i = 1; i < argc && argv && argv[i]; ++i)
    if (isOwnUrl(argv[i])) urls.emplace_back(argv[i]);
  return urls;
}

LaunchOptions parseLaunchOptions(int argc, const char *const *argv, std::vector<std::string> &warnings)
{
  LaunchOptions options;

  auto number = [&warnings](const std::string &option, const std::string &text, double low, double high,
                            double &out)
  {
    char *end{nullptr};
    const double value{std::strtod(text.c_str(), &end)};
    if (text.empty() || !end || *end != '\0' || !std::isfinite(value) || value < low || value > high)
    {
      char range[64];
      snprintf(range, sizeof(range), "%g to %g", low, high);
      warnings.push_back(option + ": '" + text + "' is not a number from " + range);
      return false;
    }
    out = value;
    return true;
  };

  for (int i = 1; i < argc && argv && argv[i]; ++i)
  {
    // --option value, or --option=value
    std::string option{argv[i]};
    std::optional<std::string> inlineValue;
    if (const auto eq{option.find('=')}; option.rfind("--", 0) == 0 && eq != std::string::npos)
    {
      inlineValue = option.substr(eq + 1);
      option.resize(eq);
    }
    // the next argument as the option's value, unless it is another option or a url
    auto nextIsValue = [&]()
    {
      return i + 1 < argc && argv[i + 1] && std::strncmp(argv[i + 1], "--", 2) != 0 &&
             !isOwnUrl(argv[i + 1]);
    };

    if (option == "--stopped")
    {
      options.stopped = true;
      continue;
    }
    if (option == "--no-audio")
    {
      options.noAudio = true;
      continue;
    }
#if LIN
    // the jack api, connected on that side to a client: the system's ports unless one is
    // named. the jack backend's devices are its clients
    if (option == "--connect-jack-inputs" || option == "--connect-jack-outputs")
    {
      std::string client{"system"};
      if (inlineValue)
        client = *inlineValue;
      else if (nextIsValue())
        client = argv[++i];
      options.audioApi = "jack";
      (option == "--connect-jack-inputs" ? options.inputDevice : options.outputDevice) = client;
      continue;
    }
#endif

    static const char *const takingValue[]{"--tempo",         "--timesig",     "--sample-rate",
                                           "--period-size",   "--audio-api",   "--input-device",
                                           "--output-device", "--midi-input",  "--midi-output",
                                           "--dpi-scale",     "--report-param" /* [Freqlab Nova] */};
    if (std::find(std::begin(takingValue), std::end(takingValue), option) == std::end(takingValue))
      continue;

    std::string value;
    if (inlineValue)
      value = *inlineValue;
    else if (nextIsValue())
      value = argv[++i];
    else
    {
      warnings.push_back(option + " needs a value");
      continue;
    }

    double n{0};
    if (option == "--tempo" && number(option, value, 1, 999, n)) options.tempo = n;
    if (option == "--sample-rate" && number(option, value, 8000, 768000, n))
      options.sampleRate = static_cast<int32_t>(n);
    if (option == "--period-size" && number(option, value, 16, 8192, n))
      options.periodSize = static_cast<uint32_t>(n);
    if (option == "--dpi-scale" && number(option, value, 0.25, 8, n)) options.dpiScale = n;
    if (option == "--timesig")
    {
      const auto slash{value.find('/')};
      double num{0}, denom{0};
      if (slash == std::string::npos)
        warnings.push_back("--timesig: '" + value + "' is not <numerator>/<denominator>");
      else if (number(option, value.substr(0, slash), 1, 64, num) &&
               number(option, value.substr(slash + 1), 1, 64, denom))
      {
        const auto d{static_cast<uint16_t>(denom)};
        if (num != std::floor(num) || denom != d || (d & (d - 1)) != 0)
          warnings.push_back("--timesig: '" + value + "' is not a whole number over a power of two");
        else
          options.timeSignature = std::make_pair(static_cast<uint16_t>(num), d);
      }
    }
    if (option == "--report-param") options.reportParams.push_back(value);  // [Freqlab Nova]
    if (option == "--audio-api") options.audioApi = value;
    if (option == "--input-device") options.inputDevice = value;
    if (option == "--output-device") options.outputDevice = value;
    if (option == "--midi-input") options.midiInputs.push_back(value);
    if (option == "--midi-output") options.midiOutputs.push_back(value);
  }
  return options;
}

StandaloneHost *getStandaloneHost()
{
  if (!standaloneHost)
  {
    standaloneHost = std::make_unique<StandaloneHost>();
  }
  return standaloneHost.get();
}

int mainWait()
{
  while (standaloneHost->running)
  {
    using namespace std::chrono_literals;
    std::this_thread::sleep_for(1s);
  }
  return 0;
}

int mainFinish()
{
  LOGINFO("Shutting down");

  if (standaloneHost && plugin)
  {
    standaloneHost->stopAudioThread();
    standaloneHost->stopMIDIThread();

    if (standaloneHost->statePersistence() != CLAP_WRAPPER_STANDALONE_STATE_PERSIST_SESSION)
    {
      LOGINFO("The plugin keeps no session; not streaming");
    }
    else if (standaloneHost->settingsFolder.has_value())
    {
      auto savePath = *standaloneHost->settingsFolder;
      LOGINFO("Saving settings to '{}'", savePath.u8string());
      try
      {
        fs::create_directories(savePath);
        standaloneHost->saveStandaloneAndPluginSettings(savePath, "settings.clapwrapper");
      }
      catch (const fs::filesystem_error &e)
      {
        // Oh well - whatcha gonna do?
      }
    }
    else
    {
      LOGINFO("[WARNING] No Standalone Settings Path; not streaming");
    }

    standaloneHost->deactivatePlugin();
  }
  plugin.reset();
  standaloneHost.reset();

  if (entry)
  {
    entry->deinit();
  }
  return 0;
}
}  // namespace freeaudio::clap_wrapper::standalone
