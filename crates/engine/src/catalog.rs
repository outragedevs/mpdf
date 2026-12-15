//! The tool catalogue: Acrobat's "All tools" information architecture, as data.
//!
//! Every UI (the egui shell today, anything tomorrow) builds its tool panel, palette and menus
//! from this table; nothing is hard-coded in the toolkit. Each item names the command it
//! dispatches, and every one of them works in this build: mPDF lists no planned tools or tools
//! that would need an online provider (`why/removed-features.md`).
//!
//! Source of the inventory: plan/acrobat/02-ui-ux.md §2 (observed in Acrobat Pro 26.002).

#[derive(Clone, Copy, Debug)]
pub struct ToolItem {
    pub label: &'static str,
    pub icon: &'static str,
    pub command: &'static str,
    /// Further commands of the same tool, shown as a drop-down beside the entry: Acrobat's
    /// Watermark control offers Add, Update and Remove. The first is `command` itself. A UI
    /// enables each one by its own command's needs, so Update and Remove stay greyed out until
    /// the document has that kind of mark. Empty for a plain entry.
    pub actions: &'static [&'static str],
}

#[derive(Clone, Copy, Debug)]
pub struct ToolSection {
    pub title: &'static str,
    pub items: &'static [ToolItem],
}

#[derive(Clone, Copy, Debug)]
pub struct ToolGroup {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    /// Icon tint, as Acrobat colour-codes its tool families.
    pub hue: [u8; 3],
    pub sections: &'static [ToolSection],
}

const fn item(label: &'static str, icon: &'static str, command: &'static str) -> ToolItem {
    ToolItem { label, icon, command, actions: &[] }
}

/// An entry that opens a menu of `actions` (the first one is its `command`).
const fn menu_item(label: &'static str, icon: &'static str, actions: &'static [&'static str]) -> ToolItem {
    let command = match actions {
        [first, ..] => *first,
        [] => "",
    };
    ToolItem { label, icon, command, actions }
}

const RED: [u8; 3] = [0xE0, 0x3E, 0x3E];
const PURPLE: [u8; 3] = [0x8E, 0x4E, 0xE6];
const BLUE: [u8; 3] = [0x3A, 0x6F, 0xE8];
const GREEN: [u8; 3] = [0x2D, 0x9D, 0x5B];
const ORANGE: [u8; 3] = [0xE8, 0x8A, 0x1A];
const TEAL: [u8; 3] = [0x14, 0x9C, 0xA8];
const PINK: [u8; 3] = [0xD6, 0x3B, 0x8F];

pub static TOOL_GROUPS: &[ToolGroup] = &[
    ToolGroup {
        id: "export",
        label: "Export a PDF",
        icon: "file-output",
        hue: BLUE,
        sections: &[ToolSection {
            title: "Export to",
            items: &[
                item("Microsoft Word (.docx)", "file-text", "export.docx"),
                item("Image (PNG)", "image", "export.image"),
                item("Export all images", "image", "export.all_images"),
                item("Rich Text Format (.rtf)", "file-text", "export.rtf"),
                item("Text (plain)", "type", "export.text"),
            ],
        }],
    },
    ToolGroup {
        id: "fill_sign",
        label: "Fill & Sign",
        icon: "pen-line",
        hue: PURPLE,
        sections: &[ToolSection {
            title: "Fill",
            items: &[
                item("Add text", "type", "sign.fill.text"),
                item("Boxed text", "columns-3", "sign.fill.comb_text"),
                item("Checkmark", "check", "sign.fill.check"),
                item("Cross", "x", "sign.fill.cross"),
                item("Dot", "circle-dot", "sign.fill.dot"),
                item("Line", "minus", "sign.fill.line"),
                item("Date", "clock-3", "sign.fill.date"),
                item("Signature", "signature", "sign.fill.signature"),
                item("Initials", "signature", "sign.fill.initials"),
                item("Change signature", "signature", "sign.fill.signature.change"),
                item("Change initials", "signature", "sign.fill.initials.change"),
            ],
        }],
    },
    ToolGroup {
        id: "edit",
        label: "Edit a PDF",
        icon: "file-pen-line",
        hue: PINK,
        sections: &[
            ToolSection {
                title: "Modify page",
                items: &[
                    item("Edit text & images", "text-cursor-input", "edit.edit_text"),
                    item("Rotate pages", "rotate-cw", "page.rotate"),
                    item("Insert pages", "file-plus-2", "page.insert"),
                    item("Delete pages", "trash-2", "page.delete"),
                    item("Extract pages", "file-output", "page.extract"),
                    item("Organize pages", "layout-grid", "page.organize"),
                ],
            },
            ToolSection {
                title: "Add content",
                items: &[
                    item("Text", "type", "edit.text"),
                    item("Image", "image-plus", "edit.image"),
                    menu_item("Header and footer", "heading", &["edit.header_footer", "edit.header_footer.update", "edit.header_footer.remove"]),
                    menu_item("Watermark", "stamp", &["edit.watermark", "edit.watermark.update", "edit.watermark.remove"]),
                    item("Link", "link-2", "edit.link"),
                    menu_item("Background", "palette", &["edit.background", "edit.background.update", "edit.background.remove"]),
                    item("Attach file", "paperclip", "edit.attach"),
                ],
            },
        ],
    },
    ToolGroup {
        id: "create",
        label: "Create a PDF",
        icon: "file-plus-2",
        hue: RED,
        sections: &[ToolSection {
            title: "Create from",
            items: &[
                item("Single file", "file-input", "create.file"),
                item("Multiple files", "files", "create.multiple"),
                item("Separate PDFs", "files", "create.multiple_separate"),
                item("Images", "image", "create.images"),
                item("Clipboard", "copy-plus", "create.clipboard"),
                item("Blank page", "file-plus-2", "create.blank"),
            ],
        }],
    },
    ToolGroup {
        id: "combine",
        label: "Combine files",
        icon: "files",
        hue: BLUE,
        sections: &[ToolSection { title: "Combine", items: &[item("Add files to combine", "files", "page.combine")] }],
    },
    ToolGroup {
        id: "organize",
        label: "Organize pages",
        icon: "layout-grid",
        hue: GREEN,
        sections: &[
            ToolSection {
                title: "Page options",
                items: &[
                    item("Page grid", "layout-grid", "page.organize"),
                    item("Rotate", "rotate-cw", "page.rotate"),
                    item("Delete", "trash-2", "page.delete"),
                    item("Extract", "file-output", "page.extract"),
                    item("Insert", "file-plus-2", "page.insert"),
                    item("Replace", "replace", "page.replace"),
                    item("Split", "scissors", "page.split"),
                ],
            },
            ToolSection {
                title: "More",
                items: &[
                    item("Set page boxes", "square-dashed-mouse-pointer", "page.boxes"),
                    item("Crop pages", "crop", "page.crop"),
                    item("Duplicate pages", "copy-plus", "page.duplicate"),
                    item("Reverse pages", "arrow-up-down", "page.reverse"),
                    item("Page labels", "tag", "page.number"),
                ],
            },
        ],
    },
    ToolGroup {
        id: "comment",
        label: "Add comments",
        icon: "message-square-text",
        hue: ORANGE,
        sections: &[
            ToolSection {
                title: "Markup",
                items: &[
                    item("Sticky note", "sticky-note", "comment.note"),
                    item("Highlight text", "highlighter", "comment.highlight"),
                    item("Underline", "underline", "comment.underline"),
                    item("Strikethrough", "strikethrough", "comment.strikeout"),
                    item("Squiggly underline", "spline", "comment.squiggly"),
                    item("Text box", "type", "comment.freetext"),
                ],
            },
            ToolSection {
                title: "Drawing",
                items: &[
                    item("Draw freehand", "pencil", "comment.ink"),
                    item("Rectangle", "square", "comment.square"),
                    item("Oval", "circle", "comment.circle"),
                    item("Line", "minus", "comment.line"),
                    item("Arrow", "move-right", "comment.arrow"),
                    item("Cloud", "cloud", "comment.cloud"),
                    item("Stamp", "stamp", "comment.stamp"),
                ],
            },
            ToolSection {
                title: "Review",
                items: &[item("Comment list", "message-square-text", "comment.list"), item("Flatten comments", "layers", "comment.flatten")],
            },
        ],
    },
    ToolGroup {
        id: "scan",
        label: "Scan & OCR",
        icon: "scan-text",
        hue: GREEN,
        sections: &[ToolSection {
            title: "Recognize text",
            items: &[
                item("In this file", "scan-text", "ocr.recognize"),
                item("In multiple files", "files", "ocr.recognize_batch"),
                item("Enhance scanned file", "sparkles", "ocr.enhance"),
                item("Straighten scan", "ruler", "ocr.deskew"),
                item("Enhance camera image", "camera", "ocr.enhance_camera"),
            ],
        }],
    },
    ToolGroup {
        id: "protect",
        label: "Protect a PDF",
        icon: "shield-check",
        hue: BLUE,
        sections: &[
            ToolSection {
                title: "Protect",
                items: &[
                    item("Protect with password", "lock", "protect.password"),
                    item("Remove hidden information", "eye-off", "protect.remove_hidden"),
                ],
            },
            ToolSection {
                title: "Advanced options",
                items: &[item("Security properties", "shield-check", "protect.properties"), item("Remove security", "lock-open", "protect.remove")],
            },
        ],
    },
    ToolGroup {
        id: "redact",
        label: "Redact a PDF",
        icon: "rectangle-horizontal",
        hue: RED,
        sections: &[ToolSection {
            title: "Redact",
            items: &[
                item("Redact text and images", "rectangle-horizontal", "redact.mark"),
                item("Redact pages", "file-x", "redact.pages"),
                item("Find text and redact", "file-search", "redact.search"),
                item("Set properties", "settings-2", "redact.properties"),
                item("Sanitize document", "sparkles", "redact.sanitize"),
            ],
        }],
    },
    ToolGroup {
        id: "compress",
        label: "Compress a PDF",
        icon: "file-down",
        hue: RED,
        sections: &[ToolSection { title: "Optimize", items: &[item("Reduce file size", "file-down", "optimize.reduce")] }],
    },
    ToolGroup {
        id: "form",
        label: "Prepare a form",
        icon: "text-cursor-input",
        hue: PURPLE,
        sections: &[
            ToolSection {
                title: "Fields",
                items: &[
                    item("Field list", "list", "form.fields"),
                    item("Clear form", "eraser", "form.clear"),
                    item("Field properties", "settings-2", "form.field.properties"),
                    item("Tab order by rows", "rows-3", "form.tab_order.row"),
                    item("Tab order by columns", "columns-3", "form.tab_order.column"),
                    item("Calculation order", "list-ordered", "form.calculation_order"),
                    item("Flatten form fields", "layers", "form.flatten"),
                    item("Import data", "file-input", "form.import_data"),
                    item("Export data", "file-output", "form.export_data"),
                ],
            },
            ToolSection {
                title: "Add form components",
                items: &[
                    item("Text field", "text-cursor-input", "form.add.text"),
                    item("Text field table", "grid-3x3", "form.add.text_table"),
                    item("Checkbox", "check-circle-2", "form.add.checkbox"),
                    item("Radio button", "circle", "form.add.radio"),
                    item("Drop-down list", "chevron-down", "form.add.combo"),
                    item("List box", "list", "form.add.list"),
                    item("Button", "square", "form.add.button"),
                    item("Image field", "image", "form.add.image"),
                    item("Date field", "clock-3", "form.add.date"),
                    item("Digital signature", "signature", "form.add.signature"),
                ],
            },
        ],
    },
    ToolGroup {
        id: "stamp",
        label: "Add a stamp",
        icon: "stamp",
        hue: PURPLE,
        sections: &[ToolSection { title: "Stamps", items: &[item("Stamp palette", "stamp", "comment.stamp")] }],
    },
    ToolGroup {
        id: "certificate",
        label: "Use a certificate",
        icon: "badge-check",
        hue: TEAL,
        sections: &[ToolSection {
            title: "Certificates",
            items: &[
                item("Digitally sign", "signature", "sign.digital"),
                item("Validate all signatures", "badge-check", "sign.validate"),
                item("Certify (visible signature)", "badge-check", "sign.certify"),
                item("Certify (invisible signature)", "badge-check", "sign.certify_invisible"),
            ],
        }],
    },
    ToolGroup {
        id: "compare",
        label: "Compare files",
        icon: "git-compare",
        hue: PINK,
        sections: &[ToolSection { title: "Compare", items: &[item("Select files to compare", "git-compare", "doc.compare")] }],
    },
    ToolGroup {
        id: "actions",
        label: "Use guided actions",
        icon: "list-checks",
        hue: PURPLE,
        sections: &[ToolSection {
            title: "Actions list",
            items: &[
                item("Action Wizard", "list-checks", "actions.wizard"),
                item("Prepare for distribution", "send", "actions.distribution"),
                item("Optimize scanned documents", "scan-text", "actions.optimize_scans"),
            ],
        }],
    },
    ToolGroup {
        id: "accessibility",
        label: "Prepare for accessibility",
        icon: "accessibility",
        hue: PURPLE,
        sections: &[ToolSection {
            title: "Accessibility",
            items: &[
                item("Automatically tag PDF", "tag", "a11y.autotag"),
                item("Tag form fields", "tag", "a11y.autotag_fields"),
                item("Change reading options", "book-open", "a11y.reading_options"),
                item("Check for accessibility", "accessibility", "a11y.check"),
                item("Find untagged content", "search", "a11y.find_untagged"),
                item("Open accessibility report", "file-text", "a11y.report"),
                item("Add alternate text", "image", "a11y.alt_text"),
                item("Tags panel", "tag", "a11y.tags"),
            ],
        }],
    },
    ToolGroup {
        id: "standards",
        label: "Apply PDF standards",
        icon: "file-check",
        hue: RED,
        sections: &[ToolSection { title: "Standards", items: &[item("Save as PDF/A", "file-check", "standards.pdfa")] }],
    },
    ToolGroup {
        id: "javascript",
        label: "Use JavaScript",
        icon: "braces",
        hue: BLUE,
        sections: &[ToolSection {
            title: "JavaScript",
            items: &[item("Console", "braces", "tools.js_console"), item("Document JavaScripts", "file-text", "tools.document_js")],
        }],
    },
];

pub fn group(id: &str) -> Option<&'static ToolGroup> {
    TOOL_GROUPS.iter().find(|g| g.id == id)
}

/// A heading of the expanded All tools view, as Acrobat files its tools under "Create & Edit",
/// "Forms & Signatures" and so on. Every group belongs to exactly one category.
#[derive(Clone, Copy, Debug)]
pub struct ToolCategory {
    pub label: &'static str,
    /// [`ToolGroup::id`]s, in display order.
    pub groups: &'static [&'static str],
}

pub static TOOL_CATEGORIES: &[ToolCategory] = &[
    ToolCategory { label: "Create & Edit", groups: &["create", "edit", "export", "combine", "organize", "scan", "compress"] },
    ToolCategory { label: "Review & Compare", groups: &["comment", "stamp", "compare"] },
    ToolCategory { label: "Forms & Signatures", groups: &["fill_sign", "form", "certificate"] },
    ToolCategory { label: "Protect & Standardize", groups: &["protect", "redact", "accessibility", "standards"] },
    ToolCategory { label: "Customize & Automate", groups: &["actions", "javascript"] },
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_are_unique_and_every_group_has_items() {
        let mut seen = HashSet::new();
        for g in TOOL_GROUPS {
            assert!(seen.insert(g.id), "duplicate group id {}", g.id);
            assert!(g.sections.iter().any(|s| !s.items.is_empty()), "{} has no items", g.id);
        }
    }

    #[test]
    fn every_group_is_in_exactly_one_category() {
        let mut seen = HashSet::new();
        for c in TOOL_CATEGORIES {
            for id in c.groups {
                assert!(group(id).is_some(), "{} lists unknown group {id}", c.label);
                assert!(seen.insert(*id), "{id} is in two categories");
            }
        }
        assert_eq!(seen.len(), TOOL_GROUPS.len(), "a group is in no category");
    }

    #[test]
    fn commands_are_namespaced() {
        for g in TOOL_GROUPS {
            for s in g.sections {
                for i in s.items {
                    assert!(i.command.contains('.'), "{} lacks a namespace", i.command);
                }
            }
        }
    }

    #[test]
    fn menu_entries_list_registered_commands_starting_with_their_own() {
        let mut menus = 0;
        for g in TOOL_GROUPS {
            for s in g.sections {
                for i in s.items {
                    if i.actions.is_empty() {
                        continue;
                    }
                    menus += 1;
                    assert_eq!(i.actions[0], i.command, "{}: the first action is the entry's command", i.label);
                    for id in i.actions {
                        assert!(crate::commands::command(id).is_some(), "{id} is not a registered command");
                    }
                }
            }
        }
        // Watermark, Header and footer, Background: Add / Update / Remove each (Acrobat's menu).
        assert!(menus >= 3);
    }

    // Regression test for #2028: Edit text & images sat under "Add content", though it changes
    // what is already on the page; it belongs first under "Modify page".
    #[test]
    fn edit_text_and_images_is_the_first_item_under_modify_page() {
        let edit = group("edit").expect("the Edit a PDF tool");
        let section_of = |command: &str| edit.sections.iter().find(|s| s.items.iter().any(|i| i.command == command)).map(|s| s.title);
        assert_eq!(section_of("edit.edit_text"), Some("Modify page"), "Edit text & images is a Modify page tool");
        let modify = edit.sections.iter().find(|s| s.title == "Modify page").expect("a Modify page section");
        assert_eq!(modify.items.first().map(|i| i.command), Some("edit.edit_text"), "and the first one, so it is not below the fold");
        let add = edit.sections.iter().find(|s| s.title == "Add content").expect("an Add content section");
        assert!(add.items.iter().all(|i| i.command != "edit.edit_text"), "it adds nothing, so it is not listed under Add content");
    }

    #[test]
    fn every_update_and_remove_command_is_reachable_from_a_tool_entry() {
        let reachable: HashSet<&str> =
            TOOL_GROUPS.iter().flat_map(|g| g.sections.iter().flat_map(|s| s.items.iter())).flat_map(|i| i.actions.iter().copied()).collect();
        for id in crate::commands::COMMANDS
            .iter()
            .map(|c| c.id)
            .filter(|id| id.starts_with("edit.") && (id.ends_with(".update") || id.ends_with(".remove")))
        {
            assert!(reachable.contains(id), "{id} is in no tool menu");
        }
    }
}
