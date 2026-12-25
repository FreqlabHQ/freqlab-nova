cmake_minimum_required(VERSION 3.25)
project(wrapper_regression_tests LANGUAGES CXX)

# [Freqlab Nova] Named WRAC_TEST_PLUGIN upstream.
set(NOVA_TEST_PLUGIN "" CACHE PATH "Built plugin bundle used by the tests")
if(NOT IS_DIRECTORY "${NOVA_TEST_PLUGIN}")
  message(FATAL_ERROR "NOVA_TEST_PLUGIN must point to a built plugin bundle: ${NOVA_TEST_PLUGIN}")
endif()
# [Freqlab Nova] The same plugin's VST3 bundle on macOS (on Windows NOVA_TEST_PLUGIN is
# the VST3), and its standalone app. Each test runs only when its artifact exists.
set(NOVA_TEST_VST3 "" CACHE PATH "Built VST3 bundle of the plugin (macOS)")
set(NOVA_TEST_STANDALONE "" CACHE PATH "Built standalone app of the plugin")

enable_testing()

# [Freqlab Nova] The VST3 SDK's hosting classes, for vst3_wrapper and vst3_latency_cache.
function(nova_add_vst3_sdk)
  set(SMTG_ENABLE_VST3_PLUGIN_EXAMPLES OFF CACHE BOOL "" FORCE)
  set(SMTG_ENABLE_VST3_HOSTING_EXAMPLES OFF CACHE BOOL "" FORCE)
  set(SMTG_ENABLE_VSTGUI_SUPPORT OFF CACHE BOOL "" FORCE)
  set(SMTG_ADD_VST3_UTILITIES OFF CACHE BOOL "" FORCE)
  set(SMTG_RUN_VST_VALIDATOR OFF CACHE BOOL "" FORCE)
  add_subdirectory("${SDK_ROOT}" vst3sdk EXCLUDE_FROM_ALL)
endfunction()
set(SDK_ROOT "${CMAKE_CURRENT_LIST_DIR}/../vst3sdk")

function(nova_add_vst3_host name plugin)
  if(APPLE)
    set(module_source "${SDK_ROOT}/public.sdk/source/vst/hosting/module_mac.mm")
  else()
    set(module_source "${SDK_ROOT}/public.sdk/source/vst/hosting/module_win32.cpp")
  endif()
  add_executable(${name} ${ARGN}
    "${SDK_ROOT}/public.sdk/source/common/memorystream.cpp"
    "${module_source}"
    "${SDK_ROOT}/public.sdk/samples/vst-hosting/validator/source/usediids.cpp"
  )
  target_compile_features(${name} PRIVATE cxx_std_17)
  target_include_directories(${name} PRIVATE "${SDK_ROOT}")
  target_link_libraries(${name} PRIVATE sdk_hosting sdk_common base pluginterfaces)
  if(APPLE)
    set_source_files_properties("${module_source}" PROPERTIES COMPILE_FLAGS "-fobjc-arc")
    target_link_libraries(${name} PRIVATE "-framework Cocoa" "-framework CoreFoundation")
  elseif(WIN32)
    # [Freqlab Nova] windows.h's min and max macros would break std::min and std::max.
    target_compile_definitions(${name} PRIVATE NOMINMAX)
  endif()
  add_test(NAME ${name} COMMAND ${name} "${plugin}")
  set_tests_properties(${name} PROPERTIES TIMEOUT 60)
endfunction()

if(APPLE)
  find_library(AUDIO_TOOLBOX AudioToolbox REQUIRED)
  find_library(CORE_FOUNDATION CoreFoundation REQUIRED)
  find_library(CORE_MIDI CoreMIDI REQUIRED)
  foreach(test IN ITEMS au_state_recall au_latency_restart au_channel_layouts au_wrapper)
    add_executable(${test} "${test}.cpp")
    target_compile_features(${test} PRIVATE cxx_std_17)
    target_compile_options(${test} PRIVATE -Wall -Wextra -Werror)
    target_link_libraries(${test} PRIVATE "${AUDIO_TOOLBOX}" "${CORE_FOUNDATION}" "${CORE_MIDI}")
    add_test(NAME ${test} COMMAND ${test} "${NOVA_TEST_PLUGIN}")
    # A state-recall regression can deadlock, so CTest must bound execution.
    set_tests_properties(${test} PROPERTIES TIMEOUT 30)
  endforeach()
  # [Freqlab Nova] au_wrapper opens the AU's editor view offscreen.
  enable_language(OBJCXX)
  target_sources(au_wrapper PRIVATE au_view_mac.mm)
  set_source_files_properties(au_view_mac.mm PROPERTIES COMPILE_FLAGS "-fobjc-arc")
  target_link_libraries(au_wrapper PRIVATE "-framework AppKit")
  # [Freqlab Nova]
  if(IS_DIRECTORY "${NOVA_TEST_VST3}")
    enable_language(OBJCXX)
    nova_add_vst3_sdk()
    nova_add_vst3_host(vst3_wrapper "${NOVA_TEST_VST3}" vst3_wrapper.cpp test_view_mac.mm)
    set_source_files_properties(test_view_mac.mm PROPERTIES COMPILE_FLAGS "-fobjc-arc")
  endif()
elseif(WIN32)
  nova_add_vst3_sdk()
  nova_add_vst3_host(vst3_latency_cache "${NOVA_TEST_PLUGIN}" vst3_latency_cache/main.cpp)
  set_tests_properties(vst3_latency_cache PROPERTIES TIMEOUT 30)
  nova_add_vst3_host(vst3_wrapper "${NOVA_TEST_PLUGIN}" vst3_wrapper.cpp)  # [Freqlab Nova]
else()
  message(FATAL_ERROR "Wrapper regression tests are supported on Windows and macOS")
endif()

# [Freqlab Nova]
if(EXISTS "${NOVA_TEST_STANDALONE}")
  add_executable(standalone_smoke standalone_smoke.cpp)
  target_compile_features(standalone_smoke PRIVATE cxx_std_17)
  add_test(NAME standalone_smoke COMMAND standalone_smoke "${NOVA_TEST_STANDALONE}")
  set_tests_properties(standalone_smoke PROPERTIES TIMEOUT 30)
endif()

# [Freqlab Nova] How the standalone finds saved audio devices: a unit test of the
# standalone's own lookup, no plugin needed.
add_executable(standalone_device_lookup standalone_device_lookup.cpp
  "${CMAKE_CURRENT_LIST_DIR}/../clap-wrapper/src/detail/standalone/standalone_audio.cpp")
target_compile_features(standalone_device_lookup PRIVATE cxx_std_17)
target_include_directories(standalone_device_lookup PRIVATE
  "${CMAKE_CURRENT_LIST_DIR}/../clap-wrapper/src")
add_test(NAME standalone_device_lookup COMMAND standalone_device_lookup)
set_tests_properties(standalone_device_lookup PROPERTIES TIMEOUT 10)
