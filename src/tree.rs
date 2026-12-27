//! The rows of the two views: the folder as it is on the disk, and what changed in it.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;

use rayon::prelude::*;

use crate::git::Change;
use crate::query::{Query, comparable};
use crate::scan::{Found, Part, Seen, Source, folders_of, is_hidden, name_of};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Files,
    Changes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Folder,
    Repository,
    File,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Relative to the root. A folder's ends in "/".
    pub path: String,
    /// Several names joined by "/" when each folder only holds the next.
    pub name: String,
    pub kind: Kind,
    pub depth: usize,
    pub is_open: bool,
    /// When it, or the latest file in it, was written. 0 if that isn't recent.
    pub at: u64,
    pub change: Option<Change>,
    /// The changed files in a repository.
    pub count: usize,
}

/// A file that a scan found.
#[derive(Clone, Debug)]
pub struct File {
    part: Arc<Part>,
    index: usize,
}

impl Deref for File {
    type Target = Found;

    fn deref(&self) -> &Found {
        &self.part.files[self.index]
    }
}

impl File {
    /// The repository it changed in, relative to the root and ending in "/". The root is "".
    pub fn repository(&self) -> &str {
        match &self.part.source {
            Source::Repository(path) | Source::Folder(path) => path,
        }
    }

    pub fn since(&self) -> &str {
        &self.part.since
    }
}

/// The latest first, and the rest by name.
fn order(at: u64, name: &str) -> (Reverse<u64>, String) {
    (Reverse(at), comparable(name))
}

#[derive(Default)]
struct Folder {
    path: String,
    name: String,
    is_repository: bool,
    at: u64,
    count: usize,
    folders: HashMap<String, Folder>,
    files: Vec<File>,
}

impl Folder {
    fn insert(&mut self, file: &File) {
        let mut folder = self;
        folder.pass(file);
        for path in folders_of(&file.path) {
            let name = &path[folder.path.len()..path.len() - 1];
            if !folder.folders.contains_key(name) {
                let inner = Self {
                    path: path.to_owned(),
                    name: name.to_owned(),
                    ..Self::default()
                };
                folder.folders.insert(name.to_owned(), inner);
            }
            let Some(inner) = folder.folders.get_mut(name) else {
                return;
            };
            folder = inner;
            folder.pass(file);
        }
        folder.files.push(file.clone());
    }

    fn pass(&mut self, file: &File) {
        self.at = self.at.max(file.at);
        self.count += 1;
        self.is_repository |= file.change.is_some() && self.path == file.repository();
    }

    fn sorted_folders(&self) -> Vec<&Folder> {
        let mut folders: Vec<_> = self.folders.values().collect();
        folders.sort_by_cached_key(|folder| order(folder.at, &folder.name));
        folders
    }

    fn sorted_files(&self) -> Vec<&File> {
        let mut files: Vec<_> = self.files.iter().collect();
        files.sort_by_cached_key(|file| order(file.at, &file.path));
        files
    }

    fn collect(&self, files: &mut Vec<File>) {
        for folder in self.sorted_folders() {
            folder.collect(files);
        }
        files.extend(self.sorted_files().into_iter().cloned());
    }

    fn rows(&self, depth: usize, is_open: &dyn Fn(&Folder) -> bool, rows: &mut Vec<Row>) {
        for mut folder in self.sorted_folders() {
            let mut name = folder.name.clone();
            while !folder.is_repository && folder.files.is_empty() && folder.folders.len() == 1 {
                let Some(inner) = folder.folders.values().next() else {
                    break;
                };
                folder = inner;
                name = format!("{name}/{}", folder.name);
            }
            let is_open_now = is_open(folder);
            rows.push(Row {
                path: folder.path.clone(),
                name,
                kind: if folder.is_repository {
                    Kind::Repository
                } else {
                    Kind::Folder
                },
                depth,
                is_open: is_open_now,
                at: folder.at,
                change: None,
                count: folder.count,
            });
            if is_open_now {
                folder.rows(depth + 1, is_open, rows);
            }
        }
        rows.extend(self.sorted_files().into_iter().map(|file| Row {
            path: file.path.clone(),
            name: file.path[self.path.len()..].to_owned(),
            kind: Kind::File,
            depth,
            is_open: false,
            at: file.at,
            change: file.change,
            count: 0,
        }));
    }
}

/// What is in a folder on the disk.
struct Listed {
    name: String,
    is_folder: bool,
}

#[derive(Default)]
pub struct Tree {
    root: PathBuf,
    parts: BTreeMap<Source, Arc<Part>>,
    files: HashMap<String, File>,
    /// Files that match the search, though no scan found them.
    others: Vec<File>,
    /// The time of the latest file in each folder.
    folders: HashMap<String, u64>,
    changed: Folder,
    repositories: usize,
    /// Git can't read one of the repositories.
    pub is_refused: bool,
    latest_file: Option<File>,
    latest_change: Option<File>,
    listed: HashMap<String, Arc<Vec<Listed>>>,
}

impl Tree {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            ..Self::default()
        }
    }

    pub fn parts(&self) -> impl Iterator<Item = &Part> {
        self.parts.values().map(Arc::as_ref)
    }

    /// Takes in what a scan found. `seen` comes with the end of a scan, and what isn't there
    /// anymore goes.
    pub fn update(&mut self, parts: Vec<Part>, seen: Option<&Seen>) {
        let before = self.parts.len();
        if let Some(seen) = seen {
            self.parts.retain(|source, _| seen.has(source));
        }
        let mut is_different = self.parts.len() != before;
        for part in parts {
            let known = self.parts.get(&part.source);
            if known.is_none_or(|known| **known != part) {
                self.parts.insert(part.source.clone(), Arc::new(part));
                is_different = true;
            }
        }
        if is_different {
            self.build();
        }
        // A file may have been deleted since the search found it.
        let root = &self.root;
        self.others
            .retain(|file| root.join(&file.path).symlink_metadata().is_ok());
    }

    /// Takes in files that may match the search. Those that a scan found can be among them.
    pub fn set_others(&mut self, paths: Vec<String>) {
        let found = |path| Found {
            path,
            at: 0,
            change: None,
            from: String::new(),
        };
        let part = Arc::new(Part {
            source: Source::Folder(String::new()),
            since: String::new(),
            files: paths.into_iter().map(found).collect(),
        });
        let file = |index| File {
            part: part.clone(),
            index,
        };
        self.others = (0..part.files.len()).map(file).collect();
    }

    /// Reads folders from the disk again the next time they are shown.
    pub fn forget_listed(&mut self) {
        self.listed.clear();
    }

    fn build(&mut self) {
        self.files.clear();
        self.folders.clear();
        self.changed = Folder::default();
        self.repositories = 0;
        self.is_refused = false;
        (self.latest_file, self.latest_change) = (None, None);
        let is_later = |file: &File, latest: &Option<File>| {
            latest.as_ref().is_none_or(|latest| file.at > latest.at)
        };
        for part in self.parts.values() {
            let is_repository = matches!(part.source, Source::Repository(_));
            self.repositories += usize::from(is_repository && !part.files.is_empty());
            self.is_refused |= is_repository && part.since.is_empty();
            for index in 0..part.files.len() {
                let part = part.clone();
                let file = File { part, index };
                if file.change != Some(Change::Deleted) {
                    let folder = file.path.rfind('/').map_or("", |end| &file.path[..=end]);
                    match self.folders.get_mut(folder) {
                        Some(at) => *at = file.at.max(*at),
                        None => drop(self.folders.insert(folder.to_owned(), file.at)),
                    }
                    if is_later(&file, &self.latest_file) {
                        self.latest_file = Some(file.clone());
                    }
                    if is_repository && is_later(&file, &self.latest_change) {
                        self.latest_change = Some(file.clone());
                    }
                }
                if is_repository {
                    self.changed.insert(&file);
                }
                self.files.insert(file.path.clone(), file);
            }
        }
        for (folder, at) in self.folders.clone() {
            for outer in folders_of(&folder) {
                let latest = self.folders.entry(outer.to_owned()).or_default();
                *latest = at.max(*latest);
            }
        }
    }

    pub fn file(&self, path: &str) -> Option<&File> {
        self.files.get(path)
    }

    /// A file that is new or changed. One that is only deleted in Git is still there, and neither.
    fn on_disk(&self, path: &str) -> Option<&File> {
        let file = self.files.get(path);
        file.filter(|file| file.change != Some(Change::Deleted))
    }

    /// The file written last, which is where looking starts.
    pub fn latest(&self, view: View) -> Option<&str> {
        let latest = match view {
            View::Files => &self.latest_file,
            View::Changes => &self.latest_change,
        };
        latest.as_ref().map(|file| &*file.path)
    }

    /// The changed files in a folder that a search finds, in the order the tree has them.
    pub fn changes_in(&self, path: &str, query: &str) -> Vec<File> {
        let hits;
        let mut folder = &self.changed;
        if !query.is_empty() {
            hits = self.hits(View::Changes, query);
            folder = &hits;
        }
        for inner in folders_of(path).chain([path]) {
            let name = &inner[folder.path.len()..inner.len() - 1];
            let Some(next) = folder.folders.get(name) else {
                return Vec::new();
            };
            folder = next;
        }
        let mut files = Vec::new();
        folder.collect(&mut files);
        files
    }

    /// The change closest to a path: the latest in the innermost folder that has any.
    pub fn change_near(&self, path: &str) -> Option<&str> {
        let changes = self.files.values();
        let changes = changes
            .filter(|file| file.change.is_some_and(|change| change != Change::Deleted))
            .collect::<Vec<_>>();
        folders_of(path).rev().find_map(|folder| {
            let near = changes.iter().filter(|file| file.path.starts_with(folder));
            near.max_by_key(|file| file.at).map(|file| &*file.path)
        })
    }

    /// The files that a query finds, new and changed ones as well as the others.
    fn hits(&self, view: View, query: &str) -> Folder {
        let query = Query::new(query);
        let (is_typed, is_joined) = (query.typed_in(""), query.joined_in(""));
        let mut files = self.matching(view, &is_typed);
        let mut others = self.others_matching(view, &is_typed);
        if files.is_empty() {
            // Even when an older file has the words as typed, because a new one is more likely
            // meant.
            files = self.matching(view, &is_joined);
            if others.is_empty() {
                others = self.others_matching(view, &is_joined);
            }
        }
        let mut hits = Folder::default();
        files
            .iter()
            .chain(others)
            .for_each(|file| hits.insert(file));
        hits
    }

    fn matching(&self, view: View, is_hit: impl Fn(&str) -> bool + Sync) -> Vec<File> {
        let is_shown = |found: &Found| match view {
            View::Files => found.change != Some(Change::Deleted),
            View::Changes => found.change.is_some(),
        };
        let parts: Vec<_> = self.parts.values().collect();
        let files = parts.par_iter().flat_map(|part| {
            let files = part.files.par_iter().enumerate();
            let hits = files.filter(|(_, found)| is_shown(found) && is_hit(&found.path));
            hits.map(|(index, _)| File {
                part: Arc::clone(part),
                index,
            })
        });
        files.collect()
    }

    fn others_matching(&self, view: View, is_hit: impl Fn(&str) -> bool) -> Vec<&File> {
        let others = self.others.iter().filter(|_| view == View::Files);
        others
            .filter(|file| self.on_disk(&file.path).is_none() && is_hit(&file.path))
            .collect()
    }

    /// The files with every word of the query in their path, in the folders they're in. When there
    /// are none, a word can also be joined from several places in the path.
    pub fn search(&self, view: View, query: &str) -> Vec<Row> {
        let mut rows = Vec::new();
        self.hits(view, query).rows(0, &|_| true, &mut rows);
        rows
    }

    /// `opened` has the folders that were opened or closed by hand. Of the others, those around
    /// `start` are open.
    pub fn rows(&mut self, view: View, start: &str, opened: &HashMap<String, bool>) -> Vec<Row> {
        let mut rows = Vec::new();
        match view {
            View::Files => self.disk_rows("", 0, start, opened, &mut rows),
            View::Changes => {
                // Of several repositories, only the one that was worked in last starts open.
                let is_open = |folder: &Folder| {
                    opened.get(&folder.path).copied().unwrap_or_else(|| {
                        !folder.is_repository
                            || self.repositories == 1
                            || start.starts_with(&folder.path)
                    })
                };
                self.changed.rows(0, &is_open, &mut rows);
            }
        }
        rows
    }

    /// What is right in a folder, with nothing opened.
    pub fn inside(&mut self, folder: &str) -> Vec<Row> {
        let mut rows = Vec::new();
        self.disk_rows(folder, 0, "", &HashMap::new(), &mut rows);
        rows
    }

    fn list(&mut self, path: &str) -> Arc<Vec<Listed>> {
        if let Some(listed) = self.listed.get(path) {
            return listed.clone();
        }
        let mut listed = Vec::new();
        // A folder that is gone or can't be read shows as empty.
        for entry in fs::read_dir(self.root.join(path))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = name_of(&entry.file_name());
            if !is_hidden(&name) {
                let is_folder = entry.file_type().is_ok_and(|kind| {
                    kind.is_dir() || (kind.is_symlink() && entry.path().is_dir())
                });
                listed.push(Listed { name, is_folder });
            }
        }
        let listed = Arc::new(listed);
        self.listed.insert(path.to_owned(), listed.clone());
        listed
    }

    fn disk_rows(
        &mut self,
        folder: &str,
        depth: usize,
        start: &str,
        opened: &HashMap<String, bool>,
        rows: &mut Vec<Row>,
    ) {
        let listed = self.list(folder);
        let (mut folders, mut files) = (Vec::new(), Vec::new());
        for Listed { name, is_folder } in listed.iter() {
            let mut row = Row {
                path: format!("{folder}{name}"),
                name: name.clone(),
                kind: Kind::File,
                depth,
                is_open: false,
                at: 0,
                change: None,
                count: 0,
            };
            if *is_folder {
                row.path.push('/');
                row.kind = Kind::Folder;
                row.at = self.folders.get(&row.path).copied().unwrap_or(0);
                let by_hand = opened.get(&row.path).copied();
                row.is_open = by_hand.unwrap_or_else(|| start.starts_with(&row.path));
                folders.push(row);
            } else {
                if let Some(file) = self.on_disk(&row.path) {
                    (row.at, row.change) = (file.at, file.change);
                }
                files.push(row);
            }
        }
        folders.sort_by_cached_key(|row| order(row.at, &row.name));
        files.sort_by_cached_key(|row| order(row.at, &row.name));
        for row in folders {
            let inner = row.is_open.then(|| row.path.clone());
            rows.push(row);
            if let Some(inner) = inner {
                self.disk_rows(&inner, depth + 1, start, opened, rows);
            }
        }
        rows.extend(files);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn found(path: &str, at: u64, change: Option<Change>) -> Found {
        Found {
            path: path.to_owned(),
            at,
            change,
            from: String::new(),
        }
    }

    fn loose(files: Vec<Found>) -> Part {
        Part {
            source: Source::Folder(String::new()),
            since: String::new(),
            files,
        }
    }

    fn repository(path: &str, files: Vec<Found>) -> Part {
        Part {
            source: Source::Repository(path.to_owned()),
            since: "abc".to_owned(),
            files,
        }
    }

    fn tree(root: &Path, parts: Vec<Part>) -> Tree {
        let mut tree = Tree::new(root.to_owned());
        tree.update(parts, None);
        tree
    }

    fn drawn(rows: &[Row]) -> Vec<String> {
        let line = |row: &Row| {
            let mark = match (row.kind, row.is_open) {
                (Kind::File, _) => "",
                (_, true) => "- ",
                (_, false) => "+ ",
            };
            let count = match row.kind {
                Kind::Repository => format!(" ({})", row.count),
                _ => String::new(),
            };
            format!("{}{mark}{}{count}", "  ".repeat(row.depth), row.name)
        };
        rows.iter().map(line).collect()
    }

    #[test]
    fn the_file_view_is_the_folder_on_the_disk_opened_at_the_latest_file() {
        let root = tempfile::tempdir().unwrap();
        let paths = [
            "a/old.md",
            "b/docs/plan.md",
            "b/docs/early.md",
            "b/z.ts",
            "README.md",
            "node_modules/x/index.js",
        ];
        for path in paths {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let files = vec![
            found("b/docs/early.md", 10, None),
            found("b/docs/plan.md", 20, None),
        ];
        let mut tree = tree(root.path(), vec![loose(files)]);
        let start = tree.latest(View::Files).unwrap().to_owned();
        assert_eq!(start, "b/docs/plan.md");
        let rows = tree.rows(View::Files, &start, &HashMap::new());
        let expected = [
            "- b",
            "  - docs",
            "    plan.md",
            "    early.md",
            "  z.ts",
            "+ a",
            "README.md",
        ];
        assert_eq!(drawn(&rows), expected);
        let closed = HashMap::from([("b/".to_owned(), false)]);
        let rows = tree.rows(View::Files, &start, &closed);
        assert_eq!(drawn(&rows), ["+ b", "+ a", "README.md"]);
        assert_eq!(drawn(&tree.inside("b/")), ["+ docs", "z.ts"]);
    }

    #[test]
    fn a_file_that_is_only_deleted_in_git_is_a_usual_one_on_the_disk() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(".env"), "").unwrap();
        let files = vec![found(".env", 0, Some(Change::Deleted))];
        let mut tree = tree(root.path(), vec![repository("", files)]);
        let mut change = |view| tree.rows(view, "", &HashMap::new())[0].change;
        assert_eq!(change(View::Files), None);
        assert_eq!(change(View::Changes), Some(Change::Deleted));
    }

    #[test]
    fn the_change_view_opens_the_latest_repository() {
        let app = vec![
            found(
                "projects/x/repos/app/src/deep/a.ts",
                30,
                Some(Change::Modified),
            ),
            found("projects/x/repos/app/gone.ts", 0, Some(Change::Deleted)),
        ];
        let web = vec![found(
            "projects/y/repos/web/b.ts",
            20,
            Some(Change::Untracked),
        )];
        let parts = vec![
            repository("projects/x/repos/app/", app),
            repository("projects/y/repos/web/", web),
            loose(vec![found("projects/x/docs/plan.md", 40, None)]),
        ];
        let mut tree = tree(Path::new("/none"), parts);
        let start = tree.latest(View::Changes).unwrap().to_owned();
        let rows = tree.rows(View::Changes, &start, &HashMap::new());
        let expected = [
            "- projects",
            "  - x/repos/app (2)",
            "    - src/deep",
            "      a.ts",
            "    gone.ts",
            "  + y/repos/web (1)",
        ];
        assert_eq!(drawn(&rows), expected);
        let paths =
            |files: Vec<File>| -> Vec<_> { files.iter().map(|file| file.path.clone()).collect() };
        let all = [
            "projects/x/repos/app/src/deep/a.ts",
            "projects/x/repos/app/gone.ts",
            "projects/y/repos/web/b.ts",
        ];
        assert_eq!(paths(tree.changes_in("projects/", "")), all);
        assert_eq!(
            paths(tree.changes_in("projects/x/repos/app/", "gone")),
            all[1..2]
        );
        assert_eq!(tree.change_near("projects/y/docs/new.md"), Some(all[2]));
        assert_eq!(tree.change_near("elsewhere/new.md"), None);
    }

    #[test]
    fn a_search_keeps_the_folders_of_what_it_finds() {
        let web = vec![
            found("projects/y/web/plan.ts", 20, Some(Change::Modified)),
            found("projects/y/web/plan.old", 0, Some(Change::Deleted)),
        ];
        let docs = vec![
            found("projects/x/docs/plan.md", 40, None),
            found("projects/x/docs/\u{1100}\u{1161}.md", 50, None),
        ];
        let tree = tree(
            Path::new("/none"),
            vec![loose(docs), repository("projects/y/web/", web)],
        );
        let rows = tree.search(View::Files, "x PLAN");
        assert_eq!(drawn(&rows), ["- projects/x/docs", "  plan.md"]);
        assert_eq!(tree.search(View::Files, "가").len(), 2);
        let rows = tree.search(View::Changes, "plan");
        assert_eq!(
            drawn(&rows),
            ["- projects/y/web (2)", "  plan.ts", "  plan.old"]
        );
    }

    #[test]
    fn a_search_that_finds_nothing_joins_the_starts_of_words() {
        let paths = [
            "projects/PROJ-123/api/config/production.py",
            "projects/web/src/CartSummary.tsx",
            "docs/apiconfig.md",
        ];
        let files = paths.map(|path| found(path, 1, None)).to_vec();
        let tree = tree(Path::new("/none"), vec![loose(files)]);
        let search = |query: &str| -> Vec<_> {
            let rows = tree.search(View::Files, query);
            let files = rows.into_iter().filter(|row| row.kind == Kind::File);
            files.map(|row| row.path).collect()
        };
        assert_eq!(search("proj123production.py"), [paths[0]]);
        assert_eq!(search("123PROD config"), [paths[0]]);
        assert_eq!(search("websum"), [paths[1]], "in camel case");
        assert_eq!(search("apiconfig"), [paths[2]], "as it is, so only that");
        for query in ["configapi", "apiduction", "pcp", "@@"] {
            assert_eq!(search(query), [""; 0], "{query}");
        }
    }

    #[test]
    fn a_search_finds_other_files_too_but_none_of_them_hides_a_new_one() {
        let new = vec![
            found("api/src/cart.py", 10, None),
            found("api/src/gone.py", 0, Some(Change::Deleted)),
        ];
        let mut tree = tree(Path::new("/none"), vec![repository("", new)]);
        let others = [
            "api/src/cart.py",
            "api/src/gone.py",
            "lib/apicart.js",
            "web/api/cart.js",
        ];
        tree.set_others(others.map(str::to_owned).to_vec());
        let search = |view, query: &str| -> Vec<_> {
            let rows = tree.search(view, query).into_iter();
            let files = rows.filter(|row| row.kind == Kind::File);
            files.map(|row| (row.path, row.at)).collect()
        };
        let [cart, gone, joined, web] = others.map(|path| (path.to_owned(), 0));
        let new = (cart.0, 10);
        assert_eq!(
            search(View::Files, "cart"),
            [new.clone(), joined.clone(), web]
        );
        assert_eq!(search(View::Files, "apicart"), [new.clone(), joined]);
        assert_eq!(
            search(View::Files, "gone"),
            [gone],
            "it's still on the disk"
        );
        assert_eq!(search(View::Changes, "apigone").len(), 1);
        assert_eq!(search(View::Changes, "lib"), []);
    }

    #[test]
    fn a_part_read_again_takes_the_place_of_what_it_had() {
        let change = |path, at| found(path, at, Some(Change::Modified));
        let a = |files| repository("a/", files);
        let mut tree = tree(
            Path::new("/none"),
            vec![
                a(vec![change("a/x.ts", 10), change("a/y.ts", 20)]),
                repository("b/", vec![change("b/z.ts", 5)]),
            ],
        );
        tree.update(vec![a(vec![change("a/x.ts", 10)])], None);
        assert_eq!(tree.latest(View::Changes), Some("a/x.ts"));
        let rows = tree.search(View::Changes, "");
        assert_eq!(drawn(&rows), ["- a (1)", "  x.ts", "- b (1)", "  z.ts"]);
        tree.update(Vec::new(), Some(&Seen::default()));
        assert_eq!(tree.latest(View::Changes), None);
    }
}
