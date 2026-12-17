//! Where this host's plugins are: the ones that come with the app, and the user's own in a folder of the
//! app's config. Reading the folders and copying one in are `guesthouse_plugins_core`'s.

use super::payloads::take_out_now;
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::machine::load_all;
use guesthouse_plugins_core::{AppPlugins, Entry, Listing, MachinePlugins, Source};
use std::path::Path;

/// Every plugin there is.
pub fn listing(context: &Context) -> Listing {
    guesthouse_plugins_core::list(&context.paths.shipped_plugins(), &context.paths.your_plugins())
}

/// Adds the plugin in `from` to the user's plugins, in place of an earlier copy. A machine that agreed
/// to the earlier copy asks again before it runs this one, as its files are not the ones agreed to.
pub fn install(context: &Context, from: &Path) -> Result<Entry> {
    if from.is_file() {
        let package = guesthouse_plugins_core::archive::open(from)?;
        package.manifest.fits_guesthouse(env!("CARGO_PKG_VERSION"))?;
        return Ok(guesthouse_plugins_core::install(package.folder(), &context.paths.your_plugins())?);
    }
    Ok(guesthouse_plugins_core::install(from, &context.paths.your_plugins())?)
}

/// Takes the plugin off every machine and deletes the user's copy. One that comes with the app stays,
/// and is turned off for each machine instead. A machine running it ends it once its file says so, and
/// takes its payload out of the guest at once; any other, at its next start.
pub fn remove(context: &Context, id: &str) -> Result<Entry> {
    let listing = listing(context);
    let Some(entry) = listing.find(id).cloned() else {
        return Err(Failure(format!("There is no plugin called {id}.")));
    };
    if entry.source == Source::App {
        return Err(Failure(format!(
            "{} comes with the app, so it stays. Turn it off for each machine instead.",
            entry.manifest.name
        )));
    }
    let (machines, _) = load_all(context);
    for machine in machines {
        let folder = machine.folder(context);
        let mut record = MachinePlugins::read(&folder);
        if record.plugins.contains_key(id) {
            record.take_off(&entry.manifest);
            record.write(&folder)?;
            take_out_now(context, &machine, id);
        }
    }
    let file = context.paths.plugin_settings();
    let mut app = AppPlugins::read(&file);
    if app.settings.remove(id).is_some() {
        app.write(&file)?;
    }
    guesthouse_plugins_core::remove(&context.paths.your_plugins(), id)?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Machine;
    use crate::testing::{Scratch, scratch_context};
    use std::fs;

    pub(crate) const EXTERNAL: &str = "api = 1\nid = \"watcher\"\nname = \"Watcher\"\nversion = \"1.0.0\"\n\
        run = \"external\"\ncapabilities = [\"events\"]\n";

    #[test]
    fn removing_takes_the_plugin_off_every_machine_and_leaves_the_apps_own() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let download = scratch.write("download/plugin.toml", EXTERNAL);
        let entry = install(&context, download.parent().unwrap()).unwrap();
        let machine = Machine::new("win", "Win", "/d/win", "/v");
        fs::create_dir_all(machine.folder(&context)).unwrap();
        machine.save(&context).unwrap();
        let mut record = MachinePlugins::default();
        record.agree(&entry.manifest, "0");
        record.write(&machine.folder(&context)).unwrap();
        assert_eq!(listing(&context).entries.len(), 1);
        remove(&context, "watcher").unwrap();
        assert!(MachinePlugins::read(&machine.folder(&context)).plugins.is_empty());
        assert!(listing(&context).entries.is_empty());
        assert_eq!(remove(&context, "watcher").unwrap_err().0, "There is no plugin called watcher.");
        fs::create_dir_all(context.paths.shipped_plugins().join("watcher")).unwrap();
        fs::write(context.paths.shipped_plugins().join("watcher/plugin.toml"), EXTERNAL).unwrap();
        let error = remove(&context, "watcher").unwrap_err();
        assert!(error.0.starts_with("Watcher comes with the app"), "{error}");
    }
}
