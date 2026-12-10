//! A component that answers the `command` face.
//!
//! It adds one slash command, `/hello`, that the host exposes as `cmd.hello`
//! so it can be bound in `keybindings.json`.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "command-plugin",
    generate_all,
});

use exports::wind_pi::plugin::command::{CommandOutcome, CommandSpec};
use exports::wind_pi::plugin::init::Registration;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "command".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::command::Guest for Component {
    fn command_list(_handle: u32) -> Vec<CommandSpec> {
        vec![CommandSpec {
            name: "hello".to_string(),
            description: "greets whoever is named in the arguments".to_string(),
        }]
    }

    fn command_run(_handle: u32, name: String, args: String) -> CommandOutcome {
        if name != "hello" {
            return CommandOutcome::Error(format!("unknown command: {name}"));
        }
        let who = args.trim();
        if who.is_empty() {
            return CommandOutcome::Done("hello".to_string());
        }
        CommandOutcome::Done(format!("hello, {who}"))
    }
}

export!(Component);
