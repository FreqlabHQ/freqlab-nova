// Copyright 2020-2023 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

//! [Freqlab Nova] One WebView2 environment per data folder and options on this thread,
//! shared by every webview created with them (`crate::shared_environment` has the rules).
//!
//! WebView2 objects belong to the thread that created them, and a plug-in host builds all
//! its editors on one UI thread, so "per thread" is "per process" in practice.

use std::cell::RefCell;

use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
  core::{HSTRING, PCWSTR, PWSTR},
  Win32::Foundation::E_POINTER,
};

use crate::shared_environment::{Acquire, LeaseId, SharedEnvironments};

/// What makes two environments interchangeable: Microsoft requires the same options for
/// every environment on one data folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EnvironmentKey {
  pub(super) data_directory: String,
  pub(super) browser_arguments: String,
  pub(super) language: String,
  pub(super) browser_extensions: bool,
  pub(super) scroll_bar_style: i32,
}

type Outcome = windows::core::Result<(ICoreWebView2Environment, EnvironmentLease)>;
type Waiter = Box<dyn FnOnce(Outcome)>;

thread_local! {
  static ENVIRONMENTS: RefCell<SharedEnvironments<EnvironmentKey, ICoreWebView2Environment, Waiter>> =
    const { RefCell::new(SharedEnvironments::new()) };
}

/// A webview's hold on its environment. The environment is released with the last lease.
pub(super) struct EnvironmentLease(LeaseId<EnvironmentKey>);

impl EnvironmentLease {
  /// Forgets this environment so the next webview gets a fresh one. Webviews already on it
  /// keep working (or fail) on their own.
  pub(super) fn forget(&self) {
    let forgotten = ENVIRONMENTS.with(|cache| cache.borrow_mut().forget(&self.0));
    if forgotten.is_some() {
      log::info!(
        "WebView2: the environment for {} is retired; the next editor creates a new one",
        self.0.key.data_directory
      );
    }
  }
}

impl Drop for EnvironmentLease {
  fn drop(&mut self) {
    // Dropped outside the borrow: releasing COM objects can run WebView2 code.
    let released = ENVIRONMENTS.with(|cache| cache.borrow_mut().release(&self.0));
    if released.is_some() {
      log::info!(
        "WebView2: the last editor using {} closed; its environment is released",
        self.0.key.data_directory
      );
    }
  }
}

/// Gets the environment for `key`, creating it with `options` unless another webview already
/// has it or is creating it. `done` runs once with the environment and a lease on it, or the
/// creation error; it can run before this returns.
pub(super) fn acquire(
  key: EnvironmentKey,
  options: ICoreWebView2EnvironmentOptions,
  done: impl FnOnce(Outcome) + 'static,
) {
  let (acquired, unused) =
    ENVIRONMENTS.with(|cache| cache.borrow_mut().acquire(key.clone(), Box::new(done)));
  match acquired {
    Acquire::Ready(environment, lease) => {
      if let Some(done) = unused {
        done(Ok((environment, EnvironmentLease(lease))));
      }
    }
    Acquire::Joined => {}
    Acquire::Create(generation) => create(key, generation, options),
  }
}

fn create(key: EnvironmentKey, generation: u64, options: ICoreWebView2EnvironmentOptions) {
  let data_directory = HSTRING::from(key.data_directory.as_str());
  let completion_key = key.clone();
  let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
    move |error_code, environment| {
      let result = error_code.and_then(|()| environment.ok_or_else(|| E_POINTER.into()));
      if let Ok(environment) = &result {
        describe(environment);
      }
      complete(&completion_key, generation, result);
      Ok(())
    },
  ));
  let started = unsafe {
    CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data_directory, &options, &handler)
  };
  if let Err(error) = started {
    complete(&key, generation, Err(error));
  }
}

fn complete(
  key: &EnvironmentKey,
  generation: u64,
  result: windows::core::Result<ICoreWebView2Environment>,
) {
  // Waiters run after the borrow ends: they create controllers or retry, which acquires again.
  let waiters = ENVIRONMENTS.with(|cache| cache.borrow_mut().complete(key, generation, result));
  for (waiter, outcome) in waiters {
    waiter(outcome.map(|(environment, lease)| (environment, EnvironmentLease(lease))));
  }
}

/// Logs the runtime version (for support reports) and watches for a newer one.
fn describe(environment: &ICoreWebView2Environment) {
  let mut version = PWSTR::null();
  let version = match unsafe { environment.BrowserVersionString(&mut version) } {
    Ok(()) => take_pwstr(version),
    Err(error) => format!("unknown ({error})"),
  };
  log::info!("WebView2 environment created on runtime {version}");

  // The running browser process keeps its version until every webview on it is gone; the
  // environment is dropped with its last editor, so the next editor opened after that runs
  // on the new runtime.
  let mut token = 0;
  let watched = unsafe {
    environment.add_NewBrowserVersionAvailable(
      &NewBrowserVersionAvailableEventHandler::create(Box::new(move |_, _| {
        let mut available = PWSTR::null();
        let available = match unsafe {
          GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut available)
        } {
          Ok(()) => take_pwstr(available),
          Err(_) => "a newer version".to_string(),
        };
        log::info!(
          "WebView2 runtime {available} was installed; editors move to it once every editor of this plugin in this host has closed (now on {version})"
        );
        Ok(())
      })),
      &mut token,
    )
  };
  if let Err(error) = watched {
    log::debug!("WebView2: not watching for runtime updates: {error}");
  }
}
