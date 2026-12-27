use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lilia_contracts::BUILTIN_AGENTS;
use lilia_product::visible_line;

use crate::profile_store::shortened_display_name;
use crate::subagent::{
    CustomAgentDefinition, DEFAULT_SUBAGENT_MAX_STEPS, agent_directories, definitions_in,
    project_agent_directories,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentOrigin {
    Builtin,
    User,
    Project,
}

/// Which tools an agent works with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentTools {
    OfConversation,
    Named {
        usable: Vec<String>,
        /// Nothing here is called like that, or a subagent may not use it.
        unusable: Vec<String>,
    },
}

/// An agent that a conversation can send off, as it is defined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentListing {
    pub origin: AgentOrigin,
    pub name: String,
    pub display_name: Option<String>,
    pub description: String,
    pub tools: AgentTools,
    pub is_read_only: bool,
    pub max_steps: u32,
    /// `None` if it uses that of the conversation.
    pub model: Option<String>,
    pub path: Option<PathBuf>,
    /// Where the agent of the same name is that is used in place of this one.
    pub replaced_by: Option<AgentOrigin>,
    /// Where the one is that this one is used in place of.
    pub replaces: Option<AgentOrigin>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCatalog {
    pub agents: Vec<AgentListing>,
    /// The files that define nothing.
    pub unreadable: Vec<(AgentOrigin, PathBuf)>,
}

impl AgentCatalog {
    /// `usable_tools` are those that a subagent of a conversation can have.
    pub(crate) fn read(
        lilia_home: &Path,
        user_home: Option<&Path>,
        project: Option<&Path>,
        usable_tools: &[String],
    ) -> Self {
        let builtin = BUILTIN_AGENTS.iter().map(|agent| AgentListing {
            origin: AgentOrigin::Builtin,
            name: agent.name.to_owned(),
            display_name: Some(agent.display_name.to_owned()),
            description: agent.description.to_owned(),
            tools: AgentTools::OfConversation,
            is_read_only: false,
            max_steps: DEFAULT_SUBAGENT_MAX_STEPS,
            model: None,
            path: None,
            replaced_by: None,
            replaces: None,
        });
        let mut catalog = Self {
            agents: builtin.collect(),
            unreadable: Vec::new(),
        };
        for directory in agent_directories(Some(lilia_home), user_home) {
            catalog.add(AgentOrigin::User, &directory, usable_tools);
        }
        for directory in project
            .iter()
            .flat_map(|one| project_agent_directories(one))
        {
            catalog.add(AgentOrigin::Project, &directory, usable_tools);
        }
        catalog.note_replaced();
        catalog
    }

    fn add(&mut self, origin: AgentOrigin, directory: &Path, usable_tools: &[String]) {
        for definition in definitions_in(directory) {
            match definition {
                Ok(agent) => self.agents.push(listing(origin, agent, usable_tools)),
                Err(path) => self.unreadable.push((origin, path)),
            }
        }
    }

    /// Of those with the same name the last one is used.
    fn note_replaced(&mut self) {
        let mut last: HashMap<String, usize> = HashMap::new();
        for index in 0..self.agents.len() {
            let key = self.agents[index].name.to_ascii_lowercase();
            if let Some(before) = last.insert(key, index) {
                self.agents[index].replaces = Some(self.agents[before].origin);
            }
        }
        for index in 0..self.agents.len() {
            let used = last[&self.agents[index].name.to_ascii_lowercase()];
            if used != index {
                self.agents[index].replaced_by = Some(self.agents[used].origin);
                self.agents[index].replaces = None;
            }
        }
    }
}

fn listing(
    origin: AgentOrigin,
    agent: CustomAgentDefinition,
    usable_tools: &[String],
) -> AgentListing {
    AgentListing {
        origin,
        display_name: agent
            .display_name
            .as_deref()
            .and_then(shortened_display_name),
        is_read_only: agent.is_read_only(),
        max_steps: agent.own_max_steps(),
        model: agent.own_model().map(str::to_owned),
        tools: if agent.allowed_tools.is_empty() {
            AgentTools::OfConversation
        } else {
            let (usable, unusable) = agent
                .allowed_tools
                .into_iter()
                .partition(|tool| usable_tools.contains(tool));
            AgentTools::Named { usable, unusable }
        },
        name: visible_line(&agent.name),
        description: visible_line(&agent.description.unwrap_or_default()),
        path: Some(agent.path),
        replaced_by: None,
        replaces: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_says_which_agent_of_a_name_is_used_and_what_it_can_do() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let write = |directory: PathBuf, name: &str, text: &str| {
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join(name), text).unwrap();
        };
        let own = home.path().join("agents");
        write(own.clone(), "a.md", "---\nname: Check\n---\nLook.");
        write(own.clone(), "empty.md", "\n");
        write(own, "explorer.md", "Explore as I like it.");
        write(
            project.path().join(".lilia/agents"),
            "check.md",
            "---\nname: check\ntools: workspace.read_file, Read\npermissionMode: plan\nmax_steps: 500\nmodel: inherit\n---\nLook.",
        );
        let tools = [String::from("workspace.read_file")];

        let catalog = AgentCatalog::read(home.path(), None, Some(project.path()), &tools);

        let find = |origin, name: &str| {
            let mut agents = catalog.agents.iter();
            agents
                .find(|agent| agent.origin == origin && agent.name == name)
                .unwrap()
        };
        let mine = find(AgentOrigin::User, "Check");
        assert_eq!(mine.replaced_by, Some(AgentOrigin::Project));
        assert_eq!(mine.tools, AgentTools::OfConversation);
        let used = find(AgentOrigin::Project, "check");
        assert_eq!(
            (used.replaces, used.replaced_by),
            (Some(AgentOrigin::User), None)
        );
        assert!(used.is_read_only);
        assert_eq!(used.max_steps, 100);
        assert_eq!(used.model, None);
        let named = AgentTools::Named {
            usable: vec!["workspace.read_file".into()],
            unusable: vec!["Read".into()],
        };
        assert_eq!(used.tools, named);
        let builtin = find(AgentOrigin::Builtin, "explorer");
        assert_eq!(builtin.replaced_by, Some(AgentOrigin::User));
        assert_eq!(catalog.unreadable.len(), 1);
        assert!(catalog.unreadable[0].1.ends_with("empty.md"));
    }
}
