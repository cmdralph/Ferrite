//! Journal-driven incremental processing: the DOM's mutation journal
//! (`ferrite_dom::mutation`) turned into style invalidation and resource
//! discovery.
//!
//! The page records every change to its document once the first discovery
//! pass is done. [`Page::apply_mutations`] drains the journal (before each
//! restyle, after each parser chunk, after each script) and applies it:
//!
//! - inserted connected subtrees are scanned for everything the first pass
//!   handles (`<style>`, `<link>`, `<img>`, `<base>`, `<meta>`, `<title>`,
//!   `<object>`, `<script>`, `xml-stylesheet` processing instructions):
//!   it is "the whole document inserted";
//! - removed subtrees unbind (their sheets leave the cascade, their images
//!   and objects are dropped);
//! - attribute changes rebind (`img` sources, `link`/`style` sheets, `base`
//!   URL and target, `meta` referrer, `object` data, `script` `src`);
//! - `<style>` text changes reparse that sheet; `<title>` text changes
//!   update the title;
//! - the stylist is told about every child list, attribute and character
//!   data change (selectors decide what restyles).
//!
//! Binding is idempotent per node, so a node moved within one drain keeps
//! its resources. A journal that overflowed is a full rescan.

use std::collections::HashSet;

use ferrite_dom::{Mutation, Mutations, Namespace, NodeData, NodeFlags, NodeId, QualName, atoms};
use ferrite_gfx::compat::{CompatArea, report};

use super::{Page, SheetBlocking, SheetSource, meta_referrer_policy, rel_tokens};

/// Drains with more records than this restyle everything instead of
/// invalidating record by record (a few hundred thousand selector checks
/// cost more than one full restyle).
const MAX_INCREMENTAL_RECORDS: usize = 50_000;

/// What a drain's scans and unbinds found that needs a document-wide
/// update afterwards.
#[derive(Default)]
pub(super) struct Found {
    /// Sheet owners registered by this drain's scans (their text and
    /// attributes are current: no resync).
    sheets: HashSet<NodeId>,
    title: bool,
    base: bool,
    icons: bool,
}

/// Whether `a` precedes `b` in tree order (DOM §4.2 "preceding").
fn tree_order_precedes(doc: &ferrite_dom::Document, a: NodeId, b: NodeId) -> bool {
    if a == b {
        return false;
    }
    let mut chain_a: Vec<NodeId> = doc.ancestors(a).collect();
    let mut chain_b: Vec<NodeId> = doc.ancestors(b).collect();
    chain_a.reverse();
    chain_b.reverse();
    let common = chain_a
        .iter()
        .zip(&chain_b)
        .take_while(|(x, y)| x == y)
        .count();
    match (chain_a.get(common), chain_b.get(common)) {
        // `a` is an ancestor of `b`.
        (None, Some(_)) => true,
        // `b` is an ancestor of `a`, or they are not in one tree.
        (_, None) => false,
        (Some(&x), Some(&y)) => {
            if common == 0 {
                return false;
            }
            let mut s = doc.next_sibling(x);
            while let Some(n) = s {
                if n == y {
                    return true;
                }
                s = doc.next_sibling(n);
            }
            false
        }
    }
}

impl Page {
    /// Drain the mutation journal and apply what scripts (or the engine)
    /// changed.
    pub(crate) fn apply_mutations(&mut self) {
        if self.doc.has_mutations() {
            let m = self.doc.take_mutations();
            self.process_mutations(m, false);
        }
    }

    /// Drain the mutation journal after the HTML parser ran: everything it
    /// inserted is parser-inserted (style sheets may block rendering and
    /// scripts; script elements wait for their end tag).
    pub(crate) fn apply_parser_mutations(&mut self) {
        if self.doc.has_mutations() {
            let m = self.doc.take_mutations();
            self.process_mutations(m, true);
        }
    }

    /// Apply drained journal records (`parser`: the HTML parser made
    /// them).
    pub(crate) fn process_mutations(&mut self, m: Mutations, parser: bool) {
        if m.overflowed {
            self.rescan(parser);
            return;
        }
        if m.records.is_empty() {
            return;
        }
        // Before the first restyle there is nothing to invalidate: it is a
        // full one.
        let invalidate = self.styled && m.records.len() <= MAX_INCREMENTAL_RECORDS;
        if self.styled && !invalidate {
            self.stylist.invalidate_sheets();
            self.full_restyle = true;
        }
        let mut added: Vec<NodeId> = Vec::new();
        let mut removed: Vec<NodeId> = Vec::new();
        let mut parents: Vec<NodeId> = Vec::new();
        let mut attrs: Vec<(NodeId, QualName, Option<String>)> = Vec::new();
        let mut texts: Vec<NodeId> = Vec::new();
        for record in m.records {
            match record {
                Mutation::ChildList {
                    parent,
                    added: a,
                    removed: r,
                    ..
                } => {
                    parents.push(parent);
                    added.extend(a);
                    removed.extend(r);
                }
                Mutation::Attribute { element, name, old } => attrs.push((element, name, old)),
                Mutation::CharacterData { node, .. } => texts.push(node),
            }
        }
        let mut found = Found::default();

        // Removed subtrees that are not in the document any more unbind
        // (a node moved within this drain is connected and keeps its
        // resources).
        let mut seen: HashSet<NodeId> = HashSet::new();
        for &r in &removed {
            if seen.insert(r) && self.doc.get(r).is_some() && !self.doc.is_connected(r) {
                self.unbind_removed(r, &mut found);
            }
        }

        // The topmost connected inserted nodes, in record order.
        let (roots, inserted) = self.inserted_roots(&added);
        let scanned = self.scan_inserted(&roots, parser);
        found.sheets.extend(scanned.sheets);
        found.title |= scanned.title;
        found.base |= scanned.base;
        found.icons |= scanned.icons;

        // Child list and text changes of special elements.
        let mut changed: Vec<NodeId> = Vec::new();
        let mut changed_seen: HashSet<NodeId> = HashSet::new();
        for &p in &parents {
            if changed_seen.insert(p) {
                changed.push(p);
            }
        }
        for &t in &texts {
            if let Some(p) = self.doc.parent(t)
                && changed_seen.insert(p)
            {
                changed.push(p);
            }
            if matches!(
                self.doc.get(t).map(|n| &n.data),
                Some(NodeData::ProcessingInstruction { .. })
            ) && self.sheets.iter().any(|s| s.node == t)
            {
                self.resync_sheet(t);
            }
        }
        for &p in &changed {
            if self.doc.get(p).is_some() && self.doc.is_connected(p) {
                self.children_changed(p, parser, &mut found);
            }
        }

        // Attribute changes (the first record of an attribute has its
        // value before this drain).
        let mut attr_seen: HashSet<(NodeId, QualName)> = HashSet::new();
        for (element, name, old) in attrs {
            if !attr_seen.insert((element, name.clone())) {
                continue;
            }
            if self.doc.get(element).is_none() {
                continue;
            }
            if !self.doc.is_connected(element) {
                // An element outside the document keeps its image request
                // (see `remove_img`), so a new source replaces it now.
                self.detached_attribute_changed(element, &name);
                continue;
            }
            let new = self
                .doc
                .element(element)
                .and_then(|e| e.get_attr_ns(&name.ns, &name.local))
                .map(str::to_string);
            if invalidate {
                self.stylist.invalidate_attribute_change(
                    &mut self.doc,
                    element,
                    &name.local,
                    old.as_deref(),
                    new.as_deref(),
                );
            }
            if old != new {
                if parser
                    && name.ns == Namespace::None
                    && name.local.as_str().starts_with("on")
                    && self.scripts.enabled()
                {
                    self.parser_handler_attributes
                        .push((element, name.local.clone()));
                }
                self.attribute_changed(element, &name, old.as_deref(), parser, &mut found);
            }
        }

        // Structural invalidation: the parents of inserted subtrees and of
        // removed nodes, and of changed text. Changes inside a subtree
        // inserted by this drain need none (the subtree is styled anew).
        if invalidate {
            let mut invalidated: HashSet<NodeId> = HashSet::new();
            let inserted_parents: Vec<NodeId> =
                roots.iter().filter_map(|&r| self.doc.parent(r)).collect();
            let mut targets: Vec<NodeId> = Vec::new();
            for p in inserted_parents.into_iter().chain(changed.iter().copied()) {
                // A connected parent inside an inserted subtree is in
                // `inserted` (its inserted ancestor is connected too).
                if invalidated.insert(p) && !inserted.contains(&p) {
                    targets.push(p);
                }
            }
            for p in targets {
                if self.doc.get(p).is_some() && self.doc.is_connected(p) {
                    self.stylist.invalidate_children_change(&mut self.doc, p);
                }
            }
        }

        if found.base {
            self.update_base_url();
        }
        if found.title {
            self.update_title();
        }
        if found.icons && self.favicon_requested {
            self.request_favicon();
        }
        self.refresh_author_sheets();
    }

    /// Scan the subtrees at `roots` (connected, in the document) for
    /// everything discovery handles, as if just inserted. `parser`: the
    /// HTML parser inserted them.
    pub(super) fn scan_inserted(&mut self, roots: &[NodeId], parser: bool) -> Found {
        let mut found = Found::default();
        let body = self.doc.body();
        let mut style_nodes: Vec<(NodeId, bool)> = Vec::new();
        let mut imgs: Vec<NodeId> = Vec::new();
        let mut objects: Vec<NodeId> = Vec::new();
        let mut scripts: Vec<NodeId> = Vec::new();
        let mut inputs: Vec<NodeId> = Vec::new();
        let mut meta_policy = None;
        let mut meta_preferred: Option<String> = None;
        let doc_root = self.doc.root();
        let xml = self.doc.kind == ferrite_dom::DocumentKind::Xml;
        for &root in roots {
            // Whether `<body>` came before the current node in tree order:
            // parser-inserted sheets before it block rendering. (Only the
            // parser's sheets look: script insertions skip the walk.)
            let mut seen_body = match body {
                None => false,
                Some(_) if !parser => true,
                Some(b) => !self.before_body(root, b),
            };
            let ids: Vec<NodeId> = self.doc.descendants(root).collect();
            for n in ids {
                if Some(n) == body {
                    seen_body = true;
                }
                // CSSOM §6.3.2: `xml-stylesheet` processing instructions in
                // the prolog of an XML document.
                if xml
                    && self.doc.parent(n) == Some(doc_root)
                    && matches!(
                        self.doc.node(n).data,
                        NodeData::ProcessingInstruction { .. }
                    )
                    && self.is_prolog(n)
                    && crate::documents::xml_stylesheet(&self.doc, n).is_some()
                {
                    style_nodes.push((n, true));
                    continue;
                }
                let Some(el) = self.doc.element(n) else {
                    continue;
                };
                let local = el.local_name().clone();
                match el.name.ns {
                    Namespace::Html => {}
                    Namespace::Svg if local == atoms::STYLE => {
                        style_nodes.push((n, !seen_body));
                        continue;
                    }
                    _ => continue,
                }
                if local == atoms::TITLE {
                    found.title = true;
                } else if local == atoms::STYLE || local == atoms::LINK {
                    style_nodes.push((n, !seen_body));
                    if local == atoms::LINK
                        && el
                            .get_attr(&atoms::REL)
                            .is_some_and(|r| rel_tokens(r).iter().any(|t| t == "icon"))
                    {
                        found.icons = true;
                    }
                } else if local == atoms::IMG {
                    imgs.push(n);
                } else if local == atoms::BASE {
                    found.base = true;
                } else if local == atoms::META {
                    let name = el.get_attr(&atoms::NAME).map(str::to_ascii_lowercase);
                    let equiv = el.get_attr(&atoms::HTTP_EQUIV).map(str::to_ascii_lowercase);
                    let content = el.get_attr(&atoms::CONTENT).unwrap_or("");
                    if name.as_deref() == Some("referrer") {
                        if let Some(p) = meta_referrer_policy(content) {
                            meta_policy = Some(p);
                        }
                    } else if equiv.as_deref() == Some("default-style") && meta_preferred.is_none()
                    {
                        if !content.trim().is_empty() {
                            meta_preferred = Some(content.trim().to_string());
                        }
                    } else if equiv.as_deref() == Some("refresh") {
                        report(
                            CompatArea::Html,
                            "<meta http-equiv=refresh> (ignored)",
                            content,
                        );
                    }
                } else if local == atoms::SCRIPT {
                    scripts.push(n);
                } else if local == atoms::OBJECT {
                    objects.push(n);
                } else if local == atoms::INPUT {
                    inputs.push(n);
                } else if matches!(local.as_str(), "iframe" | "frame" | "embed") {
                    report(
                        CompatArea::Html,
                        "embedded content (iframe/object/embed) not rendered",
                        local.as_str(),
                    );
                }
            }
        }
        if self.header_policy.is_none()
            && let Some(p) = meta_policy
        {
            self.referrer_policy = p;
        }
        // The preferred style sheet set name (CSSOM §6.2 "preferred CSS
        // style sheet set name"): `<meta http-equiv=default-style>` or the
        // first titled, non-alternate sheet.
        if self.preferred_set.is_none() {
            self.preferred_set = meta_preferred.or_else(|| self.first_titled_sheet(&style_nodes));
        }
        for (n, before_body) in style_nodes {
            let blocking = SheetBlocking {
                render: parser && before_body,
                scripts: parser,
            };
            self.add_sheet(n, blocking);
            found.sheets.insert(n);
        }
        for img in imgs {
            self.add_img(img);
        }
        for object in objects {
            if !self.objects.contains_key(&object) {
                self.start_object(object);
            }
        }
        // HTML "Radio Button state": a checked radio button that becomes
        // connected unchecks the rest of its group.
        crate::script::bindings::html_elements::forms::controls::radios_connected(self, &inputs);
        for script in scripts {
            self.script_inserted(script, parser);
        }
        found
    }

    /// The title of the first titled, non-alternate style sheet owner.
    fn first_titled_sheet(&self, style_nodes: &[(NodeId, bool)]) -> Option<String> {
        for &(n, _) in style_nodes {
            let Some(el) = self.doc.element(n) else {
                if let Some(pi) = crate::documents::xml_stylesheet(&self.doc, n)
                    && !pi.title.trim().is_empty()
                    && !pi.alternate
                {
                    return Some(pi.title.trim().to_string());
                }
                continue;
            };
            let title = el.get_attr(&atoms::TITLE).unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let is_style = el.local_name() == &atoms::STYLE;
            let rel = el.get_attr(&atoms::REL).map(rel_tokens).unwrap_or_default();
            let is_sheet_link = rel.iter().any(|t| t == "stylesheet");
            let alternate = rel.iter().any(|t| t == "alternate");
            if is_style || (is_sheet_link && !alternate) {
                return Some(title.to_string());
            }
        }
        None
    }

    /// Whether `node` (a child of the document) comes before its document
    /// element.
    fn is_prolog(&self, node: NodeId) -> bool {
        let mut s = self.doc.prev_sibling(node);
        while let Some(p) = s {
            if self.doc.is_element(p) {
                return false;
            }
            s = self.doc.prev_sibling(p);
        }
        true
    }

    /// Whether `node` comes before `body` in tree order without being
    /// inside it (parser-inserted sheets there block rendering).
    fn before_body(&self, node: NodeId, body: NodeId) -> bool {
        !self.doc.is_inclusive_ancestor(body, node) && tree_order_precedes(&self.doc, node, body)
    }

    /// The topmost connected nodes among a drain's inserted nodes `added`
    /// (in record order, each once), and every node of the subtrees they
    /// head.
    ///
    /// Connectedness is O(1) ([`ferrite_dom::Document::is_connected`]),
    /// and each connected inserted subtree is visited once (a subtree
    /// already visited, from an inserted node inside it, is skipped), so
    /// the cost is that of the inserted subtrees, which are scanned
    /// anyway: no walk up the ancestors per insertion, which made
    /// building a deep tree node by node quadratic. An inserted node is
    /// topmost when its parent is not inside another one.
    fn inserted_roots(&self, added: &[NodeId]) -> (Vec<NodeId>, HashSet<NodeId>) {
        let mut inserted: HashSet<NodeId> = HashSet::new();
        let mut candidates: Vec<NodeId> = Vec::new();
        for &a in added {
            if inserted.contains(&a) || self.doc.get(a).is_none() || !self.doc.is_connected(a) {
                continue;
            }
            candidates.push(a);
            let mut stack = vec![a];
            while let Some(n) = stack.pop() {
                if !inserted.insert(n) {
                    continue;
                }
                stack.extend(self.doc.children(n));
            }
        }
        let roots = candidates
            .into_iter()
            .filter(|&a| self.doc.parent(a).is_none_or(|p| !inserted.contains(&p)))
            .collect();
        (roots, inserted)
    }

    /// Unbind everything in a subtree that left the document.
    fn unbind_removed(&mut self, root: NodeId, found: &mut Found) {
        let nodes: Vec<NodeId> = self.doc.descendants(root).collect();
        for n in nodes {
            if matches!(
                self.doc.node(n).data,
                NodeData::ProcessingInstruction { .. }
            ) {
                self.remove_sheet(n);
                continue;
            }
            let Some(el) = self.doc.element(n) else {
                continue;
            };
            let local = el.local_name().clone();
            match el.name.ns {
                Namespace::Html => {}
                Namespace::Svg if local == atoms::STYLE => {
                    self.remove_sheet(n);
                    continue;
                }
                _ => continue,
            }
            if local == atoms::STYLE {
                self.remove_sheet(n);
            } else if local == atoms::LINK {
                found.icons |= self.is_icon_link(n);
                self.remove_sheet(n);
            } else if local == atoms::IMG {
                self.remove_img(n);
            } else if local == atoms::OBJECT {
                self.remove_object(n);
            } else if local == atoms::TITLE {
                found.title = true;
            } else if local == atoms::BASE {
                found.base = true;
            }
        }
    }

    /// The children (or a child's text) of connected `parent` changed.
    fn children_changed(&mut self, parent: NodeId, parser: bool, found: &mut Found) {
        let Some(el) = self.doc.element(parent) else {
            return;
        };
        let local = el.local_name().clone();
        match el.name.ns {
            Namespace::Html => {}
            Namespace::Svg if local == atoms::STYLE => {
                if !found.sheets.contains(&parent) {
                    self.resync_sheet(parent);
                }
                return;
            }
            _ => return,
        }
        if local == atoms::STYLE {
            // HTML §4.2.6: "update a style block" when its children change.
            if !found.sheets.contains(&parent) {
                self.resync_sheet(parent);
            }
        } else if local == atoms::TITLE {
            found.title = true;
        } else if local == atoms::SCRIPT {
            self.script_children_changed(parent, parser);
        } else if local == atoms::PICTURE {
            // HTML §4.8.4.3 "relevant mutations": a `source` added or
            // removed changes the image's source set.
            self.rebind_picture(parent);
        }
    }

    /// An attribute of connected `element` changed from `old`.
    fn attribute_changed(
        &mut self,
        element: NodeId,
        name: &QualName,
        old: Option<&str>,
        parser: bool,
        found: &mut Found,
    ) {
        if name.ns != Namespace::None {
            return;
        }
        let Some(el) = self.doc.element(element) else {
            return;
        };
        let local = el.local_name().clone();
        let attr = name.local.as_str();
        if el.name.ns == Namespace::Svg {
            if local == atoms::STYLE
                && matches!(attr, "media" | "type" | "title")
                && !found.sheets.contains(&element)
            {
                self.resync_style_attribute(element);
            }
            return;
        }
        if el.name.ns != Namespace::Html {
            return;
        }
        if local == atoms::IMG {
            // HTML §4.8.4.3 "relevant mutations".
            if matches!(
                attr,
                "src" | "srcset" | "sizes" | "crossorigin" | "referrerpolicy"
            ) {
                self.add_img(element);
            }
        } else if local == atoms::SOURCE {
            if matches!(attr, "src" | "srcset" | "sizes" | "media" | "type")
                && let Some(parent) = self.doc.parent(element)
                && self.doc.is_html_element(parent, &atoms::PICTURE)
            {
                self.rebind_picture(parent);
            }
        } else if local == atoms::LINK {
            let was_icon =
                attr == "rel" && old.is_some_and(|r| rel_tokens(r).iter().any(|t| t == "icon"));
            if was_icon
                || (self.is_icon_link(element) && matches!(attr, "rel" | "href" | "sizes" | "type"))
            {
                found.icons = true;
            }
            if matches!(
                attr,
                "rel" | "href" | "media" | "disabled" | "title" | "type"
            ) && !found.sheets.contains(&element)
            {
                self.resync_sheet(element);
            }
        } else if local == atoms::STYLE {
            if matches!(attr, "media" | "type" | "title") && !found.sheets.contains(&element) {
                self.resync_style_attribute(element);
            }
        } else if local == atoms::BASE {
            if matches!(attr, "href" | "target") {
                found.base = true;
            }
        } else if local == atoms::META {
            if matches!(attr, "name" | "http-equiv" | "content") {
                let more = self.scan_inserted(&[element], parser);
                found.sheets.extend(more.sheets);
            }
        } else if local == atoms::OBJECT {
            // HTML §4.8.7: changing `data` or `type` re-runs the algorithm.
            if matches!(attr, "data" | "type") {
                self.remove_object(element);
                self.start_object(element);
            }
        } else if local == atoms::SCRIPT {
            self.script_attribute_changed(element, attr, old, parser);
        }
    }

    /// An attribute of `element`, which is outside the document, changed.
    /// Only an `<img>` that has a request, or a `<source>` among such
    /// images, is affected: HTML §4.8.4.3 "relevant mutations" make the
    /// request for the new source whether or not the element is in the
    /// document, and the old request no longer fires its events.
    fn detached_attribute_changed(&mut self, element: NodeId, name: &QualName) {
        if name.ns != Namespace::None {
            return;
        }
        let Some(el) = self.doc.element(element) else {
            return;
        };
        if el.name.ns != Namespace::Html {
            return;
        }
        let attr = name.local.as_str();
        if el.local_name() == &atoms::IMG {
            if matches!(
                attr,
                "src" | "srcset" | "sizes" | "crossorigin" | "referrerpolicy"
            ) && self.img_bindings.contains_key(&element)
            {
                self.bind_img(element);
            }
        } else if el.local_name() == &atoms::SOURCE
            && matches!(attr, "src" | "srcset" | "sizes" | "media" | "type")
            && let Some(parent) = self.doc.parent(element)
            && self.doc.is_html_element(parent, &atoms::PICTURE)
        {
            let imgs: Vec<NodeId> = self
                .doc
                .children(parent)
                .filter(|&c| self.doc.is_html_element(c, &atoms::IMG))
                .filter(|c| self.img_bindings.contains_key(c))
                .collect();
            for img in imgs {
                self.bind_img(img);
            }
        }
    }

    /// Re-select the sources of the `<img>` children of a `<picture>`.
    fn rebind_picture(&mut self, picture: NodeId) {
        let imgs: Vec<NodeId> = self
            .doc
            .children(picture)
            .filter(|&c| self.doc.is_html_element(c, &atoms::IMG))
            .collect();
        for img in imgs {
            self.add_img(img);
        }
    }

    /// Start tracking (and bind) an `<img>`; rebinds a known one.
    fn add_img(&mut self, img: NodeId) {
        if self.img_set.insert(img) {
            self.img_elements.push(img);
        }
        self.bind_img(img);
    }

    /// Stop tracking an `<img>` that left the document. Its image leaves
    /// layout, but its request goes on (HTML §4.8.4.3: leaving the
    /// document is not a relevant mutation): a pending one still fires its
    /// event, and inserting the element again with the same source makes
    /// no new request.
    fn remove_img(&mut self, img: NodeId) {
        if self.img_set.remove(&img) {
            self.img_elements.retain(|&n| n != img);
        }
        self.drop_img_layout(img);
    }

    /// Forget an `<object>`'s state (it left the document, or its
    /// attributes changed).
    fn remove_object(&mut self, node: NodeId) {
        if self.objects.remove(&node).is_some() && self.resources.by_node.remove(&node).is_some() {
            self.doc
                .mark_dirty(node, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
        }
    }

    /// The journal overflowed: what changed is unknown, so treat the whole
    /// document as changed. Resources of nodes that left are unbound,
    /// everything in the document is discovered again (idempotently),
    /// inline sheets are reparsed and linked sheets whose URL changed are
    /// fetched again, and the next restyle is a full one.
    fn rescan(&mut self, parser: bool) {
        let gone: Vec<NodeId> = self
            .sheets
            .iter()
            .map(|s| s.node)
            .filter(|&n| self.doc.get(n).is_none() || !self.doc.is_connected(n))
            .collect();
        for n in gone {
            self.remove_sheet(n);
        }
        let imgs: Vec<NodeId> = self
            .img_elements
            .iter()
            .copied()
            .filter(|&n| !self.doc.is_connected(n))
            .collect();
        for n in imgs {
            self.remove_img(n);
        }
        let objects: Vec<NodeId> = self
            .objects
            .keys()
            .copied()
            .filter(|&n| !self.doc.is_connected(n))
            .collect();
        for n in objects {
            self.remove_object(n);
        }
        // Owners whose text or attributes may have changed.
        let stale: Vec<NodeId> = self
            .sheets
            .iter()
            .filter(|s| match &s.source {
                SheetSource::Inline => true,
                SheetSource::Linked { url } => {
                    self.linked_sheet_url(s.node).as_deref() != Some(url)
                }
            })
            .map(|s| s.node)
            .collect();
        for n in stale {
            self.resync_sheet(n);
        }
        let root = self.doc.root();
        self.scan_inserted(&[root], parser);
        let imgs = self.img_elements.clone();
        for img in imgs {
            self.bind_img(img);
        }
        self.update_base_url();
        self.update_title();
        self.stylist.invalidate_sheets();
        self.full_restyle = true;
        self.layout_forced = true;
        self.refresh_author_sheets();
    }

    /// The URL a `<link>` or `xml-stylesheet` owner refers to now.
    fn linked_sheet_url(&self, node: NodeId) -> Option<String> {
        let href = match self.doc.element(node) {
            Some(el) => el.get_attr(&atoms::HREF)?.to_string(),
            None => crate::documents::xml_stylesheet(&self.doc, node)?.href,
        };
        self.resolve(&href).map(|u| u.to_string())
    }
}
