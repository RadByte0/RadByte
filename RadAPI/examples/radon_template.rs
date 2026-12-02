//! Minimal template Radon demonstrating `RadAPI` v1 command registration and `radonfigs/*.toml` reload.

use rad_api::v1::{RadonHost, RadonPlugin};

struct TemplateRadon {
    greeting: String,
}

impl Default for TemplateRadon {
    fn default() -> Self {
        Self {
            greeting: "Hello from RadAPI v1!".to_owned(),
        }
    }
}

impl TemplateRadon {
    fn reload_config(&mut self, host: &RadonHost) {
        if let Some(raw) = host.read_radonfig("radon-template") {
            for line in raw.lines() {
                if let Some(val) = line.strip_prefix("greeting =") {
                    self.greeting = val.trim().trim_matches('"').to_owned();
                }
            }
        }
        host.log_info(&format!("radon-template greeting: {}", self.greeting));
    }
}

impl RadonPlugin for TemplateRadon {
    fn on_load(&mut self, host: &RadonHost) {
        host.register_command("hello");
        self.reload_config(host);
    }

    fn on_reload(&mut self, host: &RadonHost) {
        self.reload_config(host);
    }

    fn on_chat_command(&mut self, host: &RadonHost, username: &str, command: &str) -> bool {
        if command == "hello" {
            host.send_chat(username, &self.greeting);
            return true;
        }
        false
    }
}

fn main() {
    let _plugin = TemplateRadon::default();
}
