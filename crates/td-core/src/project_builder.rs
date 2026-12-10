use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::renamer::natural_cmp;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProjectBuilderError {
    #[error("Folder name cannot be empty")]
    EmptyName,
    #[error("Folder name '{0}' contains invalid path characters")]
    InvalidName(String),
    #[error("A folder named '{0}' already exists at this level")]
    DuplicateName(String),
    #[error("Invalid folder path index")]
    InvalidPath,
    #[error("Cannot remove the project root")]
    CannotRemoveRoot,
    #[error("Target project directory is not set")]
    NoTargetDirectory,
    #[error("XML parse error: {0}")]
    XmlParse(String),
    #[error("Filesystem error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderNode {
    pub name: String,
    #[serde(default)]
    pub children: Vec<FolderNode>,
}

impl FolderNode {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            children: Vec::new(),
        }
    }

    pub fn with_children(name: impl Into<String>, children: Vec<FolderNode>) -> Self {
        Self {
            name: name.into(),
            children,
        }
    }

    pub fn sort_recursive(&mut self) {
        self.children
            .sort_by(|a, b| natural_cmp(&a.name.to_lowercase(), &b.name.to_lowercase()));
        for child in &mut self.children {
            child.sort_recursive();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTemplate {
    pub name: String,
    pub description: String,
    pub folders: Vec<FolderNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFolder {
    pub relative_path: PathBuf,
    pub full_path: PathBuf,
    pub already_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateReport {
    pub created: Vec<PathBuf>,
    pub already_existed: Vec<PathBuf>,
}

pub fn default_templates() -> Vec<ProjectTemplate> {
    vec![
        ProjectTemplate {
            name: "Classic TD-Tool".into(),
            description: "Original TD-Tool folder structure (Blender, Render, Textures, SourceImages, Reference, AE)".into(),
            folders: vec![
                FolderNode::new("Blender"),
                FolderNode::new("Render"),
                FolderNode::new("Textures"),
                FolderNode::new("SourceImages"),
                FolderNode::new("Reference"),
                FolderNode::new("AE"),
            ],
        },
        ProjectTemplate {
            name: "3D / VFX Production".into(),
            description: "Structured pipeline template for multi-department 3D and VFX shots".into(),
            folders: vec![
                FolderNode::new("01_Concept"),
                FolderNode::with_children(
                    "02_Assets",
                    vec![
                        FolderNode::new("Models"),
                        FolderNode::new("Textures"),
                        FolderNode::new("Rigs"),
                        FolderNode::new("Materials"),
                    ],
                ),
                FolderNode::new("03_Scenes"),
                FolderNode::new("04_Cache"),
                FolderNode::with_children(
                    "05_Renders",
                    vec![FolderNode::new("Playblasts"), FolderNode::new("Final")],
                ),
                FolderNode::new("06_Comp"),
                FolderNode::new("07_Delivery"),
            ],
        },
        ProjectTemplate {
            name: "Motion Graphics".into(),
            description: "Organized layout for After Effects, Blender, and editorial workflows".into(),
            folders: vec![
                FolderNode::with_children(
                    "Assets",
                    vec![
                        FolderNode::new("Audio"),
                        FolderNode::new("Fonts"),
                        FolderNode::new("Footage"),
                        FolderNode::new("Graphics"),
                    ],
                ),
                FolderNode::with_children(
                    "Projects",
                    vec![
                        FolderNode::new("AE"),
                        FolderNode::new("Blender"),
                        FolderNode::new("C4D"),
                    ],
                ),
                FolderNode::new("Renders"),
                FolderNode::new("Deliverables"),
            ],
        },
    ]
}

pub fn validate_folder_name(raw: &str) -> Result<String, ProjectBuilderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProjectBuilderError::EmptyName);
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ProjectBuilderError::InvalidName(trimmed.to_string()));
    }
    const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0'];
    if trimmed.chars().any(|c| FORBIDDEN.contains(&c)) {
        return Err(ProjectBuilderError::InvalidName(trimmed.to_string()));
    }
    Ok(trimmed.to_string())
}

impl ProjectTemplate {
    pub fn get_node(&self, path: &[usize]) -> Option<&FolderNode> {
        let (&first, rest) = path.split_first()?;
        let mut current = self.folders.get(first)?;
        for &idx in rest {
            current = current.children.get(idx)?;
        }
        Some(current)
    }

    pub fn get_node_mut(&mut self, path: &[usize]) -> Option<&mut FolderNode> {
        let (&first, rest) = path.split_first()?;
        let mut current = self.folders.get_mut(first)?;
        for &idx in rest {
            current = current.children.get_mut(idx)?;
        }
        Some(current)
    }

    fn siblings_mut(&mut self, parent_path: &[usize]) -> Result<&mut Vec<FolderNode>, ProjectBuilderError> {
        if parent_path.is_empty() {
            Ok(&mut self.folders)
        } else {
            self.get_node_mut(parent_path)
                .map(|node| &mut node.children)
                .ok_or(ProjectBuilderError::InvalidPath)
        }
    }

    pub fn add_folder(
        &mut self,
        parent_path: &[usize],
        name: &str,
    ) -> Result<Vec<usize>, ProjectBuilderError> {
        let clean = validate_folder_name(name)?;
        let siblings = self.siblings_mut(parent_path)?;
        if siblings
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case(&clean))
        {
            return Err(ProjectBuilderError::DuplicateName(clean));
        }
        siblings.push(FolderNode::new(clean));
        let mut new_path = parent_path.to_vec();
        new_path.push(siblings.len() - 1);
        Ok(new_path)
    }

    pub fn rename_folder(
        &mut self,
        path: &[usize],
        new_name: &str,
    ) -> Result<(), ProjectBuilderError> {
        let (&last_idx, parent_path) = path
            .split_last()
            .ok_or(ProjectBuilderError::InvalidPath)?;
        let clean = validate_folder_name(new_name)?;
        let siblings = self.siblings_mut(parent_path)?;
        if last_idx >= siblings.len() {
            return Err(ProjectBuilderError::InvalidPath);
        }
        if siblings
            .iter()
            .enumerate()
            .any(|(i, n)| i != last_idx && n.name.eq_ignore_ascii_case(&clean))
        {
            return Err(ProjectBuilderError::DuplicateName(clean));
        }
        siblings[last_idx].name = clean;
        Ok(())
    }

    pub fn remove_folder(&mut self, path: &[usize]) -> Result<(), ProjectBuilderError> {
        if path.is_empty() {
            return Err(ProjectBuilderError::CannotRemoveRoot);
        }
        let (&last_idx, parent_path) = path
            .split_last()
            .ok_or(ProjectBuilderError::InvalidPath)?;
        let siblings = self.siblings_mut(parent_path)?;
        if last_idx >= siblings.len() {
            return Err(ProjectBuilderError::InvalidPath);
        }
        siblings.remove(last_idx);
        Ok(())
    }

    pub fn sort_alphabetically(&mut self) {
        self.folders
            .sort_by(|a, b| natural_cmp(&a.name.to_lowercase(), &b.name.to_lowercase()));
        for node in &mut self.folders {
            node.sort_recursive();
        }
    }

    pub fn flatten_relative_paths(&self) -> Vec<PathBuf> {
        fn collect(nodes: &[FolderNode], prefix: &Path, out: &mut Vec<PathBuf>) {
            for node in nodes {
                let rel = prefix.join(&node.name);
                out.push(rel.clone());
                collect(&node.children, &rel, out);
            }
        }
        let mut out = Vec::new();
        collect(&self.folders, Path::new(""), &mut out);
        out
    }

    pub fn preview_creation(&self, target_dir: &Path) -> Vec<PlannedFolder> {
        self.flatten_relative_paths()
            .into_iter()
            .map(|relative_path| {
                let full_path = target_dir.join(&relative_path);
                let already_exists = full_path.exists();
                PlannedFolder {
                    relative_path,
                    full_path,
                    already_exists,
                }
            })
            .collect()
    }

    pub fn create_folders(&self, target_dir: &Path) -> Result<CreateReport, ProjectBuilderError> {
        if target_dir.as_os_str().is_empty() {
            return Err(ProjectBuilderError::NoTargetDirectory);
        }
        if !target_dir.exists() {
            fs::create_dir_all(target_dir)
                .map_err(|e| ProjectBuilderError::Io(e.to_string()))?;
        }

        let mut created = Vec::new();
        let mut already_existed = Vec::new();

        for planned in self.preview_creation(target_dir) {
            if planned.already_exists {
                already_existed.push(planned.full_path);
            } else {
                fs::create_dir_all(&planned.full_path)
                    .map_err(|e| ProjectBuilderError::Io(e.to_string()))?;
                created.push(planned.full_path);
            }
        }

        Ok(CreateReport {
            created,
            already_existed,
        })
    }
}

/// Flattened representation of the tree for rendering in a UI list with indentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatTreeRow {
    pub path: Vec<usize>,
    pub depth: usize,
    pub name: String,
    pub has_children: bool,
    pub relative_path: String,
}

impl ProjectTemplate {
    pub fn flatten_for_ui(&self) -> Vec<FlatTreeRow> {
        fn walk(
            nodes: &[FolderNode],
            parent_idx: &[usize],
            parent_rel: &str,
            depth: usize,
            out: &mut Vec<FlatTreeRow>,
        ) {
            for (idx, node) in nodes.iter().enumerate() {
                let mut path = parent_idx.to_vec();
                path.push(idx);
                let rel = if parent_rel.is_empty() {
                    node.name.clone()
                } else {
                    format!("{parent_rel}/{}", node.name)
                };
                out.push(FlatTreeRow {
                    path: path.clone(),
                    depth,
                    name: node.name.clone(),
                    has_children: !node.children.is_empty(),
                    relative_path: rel.clone(),
                });
                walk(&node.children, &path, &rel, depth + 1, out);
            }
        }
        let mut rows = Vec::new();
        walk(&self.folders, &[], "", 0, &mut rows);
        rows
    }
}

/// Import the original TD-Tool `user_paths.xml` format:
/// `<Project_Builder><node>Blender</node><node>Assets<node>Textures</node></node></Project_Builder>`
pub fn parse_legacy_xml(xml: &str) -> Result<Vec<FolderNode>, ProjectBuilderError> {
    let mut stack: Vec<FolderNode> = Vec::new();
    let mut roots: Vec<FolderNode> = Vec::new();
    let mut rest = xml.trim();

    while !rest.is_empty() {
        if let Some(tag_start) = rest.find('<') {
            let text_before = rest[..tag_start].trim();
            if !text_before.is_empty()
                && let Some(top) = stack.last_mut()
                && top.name.is_empty()
            {
                top.name = text_before.to_string();
            }
            rest = &rest[tag_start + 1..];
            let Some(tag_end) = rest.find('>') else {
                return Err(ProjectBuilderError::XmlParse("Unclosed XML tag".into()));
            };
            let tag = rest[..tag_end].trim();
            rest = &rest[tag_end + 1..];

            if tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            if let Some(closing) = tag.strip_prefix('/') {
                if closing.trim() == "node" {
                    let finished = stack
                        .pop()
                        .ok_or_else(|| ProjectBuilderError::XmlParse("Unexpected </node>".into()))?;
                    if !finished.name.is_empty() {
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(finished);
                        } else {
                            roots.push(finished);
                        }
                    }
                }
            } else if tag == "node" || tag.starts_with("node ") {
                stack.push(FolderNode::new(""));
            }
        } else {
            break;
        }
    }

    if !stack.is_empty() {
        return Err(ProjectBuilderError::XmlParse("Unclosed <node> element".into()));
    }
    Ok(roots)
}

pub fn to_legacy_xml(nodes: &[FolderNode]) -> String {
    fn write_nodes(nodes: &[FolderNode], out: &mut String) {
        for n in nodes {
            out.push_str("<node>");
            out.push_str(&n.name);
            write_nodes(&n.children, out);
            out.push_str("</node>");
        }
    }
    let mut out = String::from("<Project_Builder>");
    write_nodes(nodes, &mut out);
    out.push_str("</Project_Builder>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn duplicate_and_invalid_names_are_rejected() {
        let mut tpl = default_templates()[0].clone();
        assert_eq!(
            tpl.add_folder(&[], "blender"),
            Err(ProjectBuilderError::DuplicateName("blender".into()))
        );
        assert_eq!(
            tpl.add_folder(&[], "bad/name"),
            Err(ProjectBuilderError::InvalidName("bad/name".into()))
        );
        assert_eq!(
            tpl.add_folder(&[], "   "),
            Err(ProjectBuilderError::EmptyName)
        );
    }

    #[test]
    fn nested_add_rename_sort_remove_and_create() {
        let mut tpl = default_templates()[0].clone();
        let new_idx = tpl.add_folder(&[0], "Scripts").unwrap();
        assert_eq!(new_idx, vec![0, 0]);
        tpl.rename_folder(&new_idx, "PythonScripts").unwrap();
        tpl.sort_alphabetically();
        assert_eq!(tpl.folders[0].name, "AE");
        assert_eq!(tpl.folders[1].name, "Blender");

        let dir = tempdir().unwrap();
        let report1 = tpl.create_folders(dir.path()).unwrap();
        assert!(report1.created.len() >= 7);
        assert!(report1.already_existed.is_empty());
        assert!(dir.path().join("Blender").join("PythonScripts").is_dir());

        let report2 = tpl.create_folders(dir.path()).unwrap();
        assert!(report2.created.is_empty());
        assert_eq!(report2.already_existed.len(), report1.created.len());
    }

    #[test]
    fn legacy_xml_roundtrip() {
        let orig = "<Project_Builder><node>Blender</node><node>Render</node><node>Assets<node>Textures</node></node></Project_Builder>";
        let parsed = parse_legacy_xml(orig).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[2].name, "Assets");
        assert_eq!(parsed[2].children[0].name, "Textures");
        assert_eq!(to_legacy_xml(&parsed), orig);
    }
}
