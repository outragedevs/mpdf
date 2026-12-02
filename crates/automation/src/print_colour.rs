//! App-managed print colour for `doc_print` (`color_management` app) and the installed printer
//! profiles it can name (`print_color_profiles`).

use pdfcraft_engine::print::colour::{self, Intent, ManagedColour, PrinterProfile};
use serde_json::{Value, json};

use crate::{Args, Automation, Result, ToolError, failed};

/// An invalid-arguments error saying `m`.
fn bad(m: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(m.into())
}

impl Automation {
    /// `doc_print`'s colour handling: `None` for `printer` (the default), else the profile, intent
    /// and black point compensation the pictures are converted with.
    pub(crate) fn managed_colour(&self, a: &Args) -> Result<Option<ManagedColour>> {
        let app = match a.opt_str("color_management")?.unwrap_or("printer") {
            "printer" => false,
            "app" => true,
            m => return Err(bad(format!("unknown color_management {m:?}: printer (the printer manages colour) or app"))),
        };
        let asked = ["color_profile", "rendering_intent", "black_point_compensation", "driver_color_off"].into_iter().find(|k| a.get(k).is_some());
        if !app {
            return match asked {
                Some(k) => Err(bad(format!("{k} needs color_management app"))),
                None => Ok(None),
            };
        }
        let name = a
            .opt_str("color_profile")?
            .ok_or_else(|| bad("color_management app needs color_profile: an ICC file or a name from print_color_profiles"))?;
        let profile = self.printer_profile(name)?;
        let intent = match a.opt_str("rendering_intent")? {
            None => Intent::RelativeColorimetric,
            Some(i) => {
                Intent::parse(i).ok_or_else(|| bad(format!("unknown rendering_intent {i:?}: perceptual, relative, saturation or absolute")))?
            }
        };
        let black_point = a.opt_bool("black_point_compensation")?.unwrap_or(true);
        Ok(Some(ManagedColour { profile, intent, black_point }))
    }

    /// The profile `name` names: an ICC file, else an installed profile's name or file name. A
    /// file is tried first so naming one doesn't read every installed profile.
    fn printer_profile(&self, name: &str) -> Result<PrinterProfile> {
        let file = self.resolve_for(name, crate::file_access::Access::Read, true);
        if let Ok(path) = &file
            && path.is_file()
        {
            return PrinterProfile::read(path).map_err(bad);
        }
        let installed = match self.installed_profiles() {
            Ok(list) => list,
            // Confined without read authority: say why the file was refused, if it was.
            Err(e) => return Err(file.err().unwrap_or(e)),
        };
        if let Some(p) = colour::find_installed(&installed, name) {
            return PrinterProfile::read(&p.path).map_err(failed);
        }
        file?;
        Err(bad(format!("color_profile {name:?} is neither an installed profile (print_color_profiles) nor an ICC file")))
    }

    /// The profiles that can be named: the system's, or, when file access is confined, those in
    /// the read root or `--root` (as `text_font_files` does), each file checked against it, links
    /// followed, before it is read. With both, the folder is the one of the two that lies inside
    /// the other, and each file is checked against both.
    fn installed_profiles(&self) -> Result<Vec<colour::InstalledProfile>> {
        let Some(roots) = &self.roots else {
            let Some(root) = &self.root else { return Ok(colour::installed_profiles()) };
            let inside = |path: &std::path::Path| self.resolve(&path.to_string_lossy(), false).is_ok();
            return Ok(colour::installed_profiles_where(std::slice::from_ref(root), &inside));
        };
        let read = roots
            .read_root()
            .ok_or_else(|| failed("automation filesystem access is not granted: read authority is absent: installed colour profiles"))?;
        // `resolve` holds a path to `--root` and to the read root. The read root passes when it is
        // inside `--root` (or there is none); when `--root` is the narrower one, that is the folder.
        // Folders that share nothing are refused, saying which is outside which.
        let folder = self.resolve(&read.to_string_lossy(), false).or_else(|outside| match &self.root {
            Some(root) => self.resolve(&root.to_string_lossy(), false).map_err(|_| outside),
            None => Err(outside),
        })?;
        let folders = vec![folder];
        let inside = |path: &std::path::Path| self.resolve(&path.to_string_lossy(), false).is_ok();
        Ok(colour::installed_profiles_where(&folders, &inside))
    }

    pub(crate) fn print_color_profiles(&self) -> Result<Value> {
        let list: Vec<Value> = self
            .installed_profiles()?
            .into_iter()
            .map(|p| json!({ "name": p.name, "path": p.path.to_string_lossy(), "color_space": if p.gray { "gray" } else { "rgb" } }))
            .collect();
        Ok(json!({ "count": list.len(), "profiles": list }))
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    /// craft-cms has no features, so its CMYK profiles are compiled into the programs whether
    /// mPDF reads them or not. `ATTRIBUTION.toml` must list exactly the bytes that are linked:
    /// a craft-cms update that changes a profile fails here until the entry is audited again.
    #[test]
    fn the_colour_profiles_linked_with_craft_cms_are_attributed() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ATTRIBUTION.toml")).unwrap();
        for (path, bytes) in [
            ("profiles/craft-coated-fogra39.icc", craft_cms::builtin::COATED_FOGRA39_ICC),
            ("profiles/photocraft-coated-cmyk.icc", craft_cms::builtin::COATED_CMYK_ICC),
        ] {
            let hash: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
            let entry = manifest
                .split("[[")
                .find(|e| e.starts_with("bundled]]") && e.contains("crate = \"craft-cms\"") && e.contains(&format!("path = \"{path}\"")));
            let entry = entry.unwrap_or_else(|| panic!("{path} is linked into the programs but has no ATTRIBUTION.toml entry"));
            assert!(entry.contains(&format!("sha256 = \"{hash}\"")), "{path}: the linked file is not the attributed one ({hash})");
        }
    }
}
