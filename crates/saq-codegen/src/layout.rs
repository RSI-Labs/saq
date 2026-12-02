//! LLVM type and layout computation for Saq values.

use saq_semantic::hir::{HirEnum, HirProgram, HirStruct};
use saq_semantic::ty::{ArraySize, Subst, Ty};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
}

impl Layout {
    pub const fn new(size: u64, align: u64) -> Self {
        Self { size, align }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnumLayout {
    pub size: u64,
    pub align: u64,
    pub payload_offset: u64,
    pub payload_size: u64,
}

pub fn align_up(value: u64, align: u64) -> u64 {
    if align == 0 {
        value
    } else {
        value.div_ceil(align) * align
    }
}

pub fn layout(
    program: &HirProgram,
    ty: &Ty,
    subst: &Subst,
    depth: usize,
) -> Result<Layout, String> {
    if depth > 64 {
        return Err("recursive type has infinite size".into());
    }
    Ok(match ty {
        Ty::Bool | Ty::I8 | Ty::U8 => Layout::new(1, 1),
        Ty::I16 | Ty::U16 => Layout::new(2, 2),
        Ty::I32 | Ty::U32 | Ty::F32 | Ty::Char => Layout::new(4, 4),
        Ty::I64 | Ty::U64 | Ty::Usize | Ty::F64 => Layout::new(8, 8),
        Ty::Ref { .. } | Ty::Ptr(_) | Ty::Rc(_) | Ty::Gc(_) | Ty::Fn { .. } | Ty::Task(_) => {
            Layout::new(8, 8)
        }
        Ty::String | Ty::Slice(_) | Ty::Closure { .. } | Ty::Dyn(_) => Layout::new(16, 8),
        Ty::Void | Ty::Never => Layout::new(0, 1),
        Ty::Array(element, size) => {
            let element_layout = layout(program, element, subst, depth + 1)?;
            let count = match size {
                ArraySize::Const(value) => *value,
                ArraySize::Param(name) => *subst
                    .consts
                    .get(name)
                    .ok_or_else(|| format!("unresolved const generic `{name}`"))?,
            };
            Layout::new(element_layout.size * count, element_layout.align)
        }
        Ty::Range(element) => {
            let element_layout = layout(program, element, subst, depth + 1)?;
            let size = element_layout.size * 2 + 1;
            let align = element_layout.align.max(1);
            Layout::new(align_up(size, align), align)
        }
        Ty::Struct(path) => {
            let structure = program
                .structs
                .get(&format!("{}::{}", path.module, path.name))
                .ok_or_else(|| format!("unknown struct `{}`", path.display()))?;
            struct_layout(program, structure, &path.args, depth + 1)?.0
        }
        Ty::Enum(path) => {
            let enumeration = program
                .enums
                .get(&format!("{}::{}", path.module, path.name))
                .ok_or_else(|| format!("unknown enum `{}`", path.display()))?;
            {
                let (layout, _) = enum_layout(program, enumeration, &path.args, depth + 1)?;
                Layout::new(layout.size, layout.align)
            }
        }
        Ty::Param(name) => {
            if let Some(ty) = subst.types.get(name) {
                layout(program, ty, subst, depth + 1)?
            } else {
                return Err(format!("unresolved generic type parameter `{name}`"));
            }
        }
        Ty::Ctor { name, .. } => return Err(format!("type constructor `{name}` is not applied")),
        Ty::Apply { constructor, .. } => {
            return Err(format!(
                "unresolved type-constructor application `{constructor}`"
            ))
        }
        Ty::Assoc { base, name, .. } => {
            return Err(format!(
                "unresolved associated type projection `{base}.{name}`"
            ))
        }
        Ty::Infer(id) => return Err(format!("unresolved inference variable `?{id}`")),
        Ty::Error => return Err("type error".into()),
    })
}

pub fn struct_layout(
    program: &HirProgram,
    structure: &HirStruct,
    args: &[Ty],
    depth: usize,
) -> Result<(Layout, BTreeMap<usize, u64>), String> {
    let subst = type_subst(&structure.generics, args);
    let mut offset = 0u64;
    let mut align = 1u64;
    let mut offsets = BTreeMap::new();
    for (index, field) in structure.fields.iter().enumerate() {
        let field_ty = field.ty.substitute(&subst);
        let field_layout = layout(program, &field_ty, &subst, depth + 1)?;
        align = align.max(field_layout.align);
        offset = align_up(offset, field_layout.align);
        offsets.insert(index, offset);
        offset += field_layout.size;
    }
    Ok((Layout::new(align_up(offset, align), align), offsets))
}

pub fn enum_layout(
    program: &HirProgram,
    enumeration: &HirEnum,
    args: &[Ty],
    depth: usize,
) -> Result<(EnumLayout, Vec<Layout>), String> {
    let subst = type_subst(&enumeration.generics, args);
    let mut max_size = 0u64;
    let mut max_align = 1u64;
    let mut variants = Vec::new();
    for variant in &enumeration.variants {
        let mut offset = 0u64;
        let mut align = 1u64;
        for field in &variant.fields {
            let field_ty = field.ty.substitute(&subst);
            let field_layout = layout(program, &field_ty, &subst, depth + 1)?;
            align = align.max(field_layout.align);
            offset = align_up(offset, field_layout.align);
            offset += field_layout.size;
        }
        let size = align_up(offset, align);
        max_size = max_size.max(size);
        max_align = max_align.max(align);
        variants.push(Layout::new(size, align));
    }
    let align = max_align.max(4);
    let payload_offset = align_up(4, align);
    let size = align_up(payload_offset + max_size, align);
    Ok((
        EnumLayout {
            size,
            align,
            payload_offset,
            payload_size: max_size,
        },
        variants,
    ))
}

pub fn type_subst(generics: &[saq_semantic::hir::GenericInfo], args: &[Ty]) -> Subst {
    let mut subst = Subst::default();
    for (generic, arg) in generics
        .iter()
        .filter(|generic| !matches!(generic.kind, saq_semantic::hir::GenericKind::Lifetime))
        .zip(args)
    {
        if matches!(generic.kind, saq_semantic::hir::GenericKind::Type) {
            subst.types.insert(generic.name.clone(), arg.clone());
        }
    }
    subst
}

pub fn llvm_ty(program: &HirProgram, ty: &Ty, subst: &Subst) -> Result<String, String> {
    Ok(match ty {
        Ty::Bool | Ty::I8 | Ty::U8 => "i8".into(),
        Ty::I16 | Ty::U16 => "i16".into(),
        Ty::I32 | Ty::U32 | Ty::Char => "i32".into(),
        Ty::F32 => "float".into(),
        Ty::I64 | Ty::U64 | Ty::Usize => "i64".into(),
        Ty::F64 => "double".into(),
        Ty::Void | Ty::Never => "void".into(),
        Ty::Ref { .. } | Ty::Ptr(_) | Ty::Rc(_) | Ty::Gc(_) | Ty::Fn { .. } | Ty::Task(_) => {
            "ptr".into()
        }
        Ty::String | Ty::Slice(_) => "{ ptr, i64 }".into(),
        Ty::Closure { .. } | Ty::Dyn(_) => "{ ptr, ptr }".into(),
        Ty::Array(element, size) => {
            let count = match size {
                ArraySize::Const(value) => *value,
                ArraySize::Param(name) => *subst
                    .consts
                    .get(name)
                    .ok_or_else(|| format!("unresolved const generic `{name}`"))?,
            };
            format!("[{} x {}]", count, llvm_ty(program, element, subst)?)
        }
        Ty::Range(element) => {
            let element_ty = llvm_ty(program, element, subst)?;
            format!("{{ {element_ty}, {element_ty}, i8 }}")
        }
        Ty::Struct(path) => {
            let structure = program
                .structs
                .get(&format!("{}::{}", path.module, path.name))
                .ok_or_else(|| format!("unknown struct `{}`", path.display()))?;
            struct_llvm_ty(program, structure, &path.args)?
        }
        Ty::Enum(path) => {
            let enumeration = program
                .enums
                .get(&format!("{}::{}", path.module, path.name))
                .ok_or_else(|| format!("unknown enum `{}`", path.display()))?;
            enum_llvm_ty(program, enumeration, &path.args)?
        }
        Ty::Param(name) => {
            if let Some(ty) = subst.types.get(name) {
                llvm_ty(program, ty, subst)?
            } else {
                return Err(format!("unresolved generic type parameter `{name}`"));
            }
        }
        Ty::Ctor { name, .. } => return Err(format!("type constructor `{name}` is not applied")),
        Ty::Apply { constructor, .. } => {
            return Err(format!(
                "unresolved type-constructor application `{constructor}`"
            ))
        }
        Ty::Assoc { base, name, .. } => {
            return Err(format!(
                "unresolved associated type projection `{base}.{name}`"
            ))
        }
        Ty::Infer(id) => return Err(format!("unresolved inference variable `?{id}`")),
        Ty::Error => return Err("type error".into()),
    })
}

pub fn struct_llvm_ty(
    program: &HirProgram,
    structure: &HirStruct,
    args: &[Ty],
) -> Result<String, String> {
    if structure.fields.is_empty() {
        return Ok("[0 x i8]".into());
    }
    let subst = type_subst(&structure.generics, args);
    let fields = structure
        .fields
        .iter()
        .map(|field| llvm_ty(program, &field.ty.substitute(&subst), &subst))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("{{ {} }}", fields.join(", ")))
}

pub fn enum_llvm_ty(
    program: &HirProgram,
    enumeration: &HirEnum,
    args: &[Ty],
) -> Result<String, String> {
    let (layout, _) = enum_layout(program, enumeration, args, 0)?;
    let payload_bytes = layout.size.saturating_sub(4);
    Ok(format!("{{ i32, [{} x i8] }}", payload_bytes))
}

pub fn variant_llvm_ty(
    program: &HirProgram,
    enumeration: &HirEnum,
    variant: usize,
    args: &[Ty],
) -> Result<String, String> {
    let subst = type_subst(&enumeration.generics, args);
    let variant = enumeration
        .variants
        .get(variant)
        .ok_or_else(|| format!("unknown variant index {variant}"))?;
    if variant.fields.is_empty() {
        return Ok("[0 x i8]".into());
    }
    let fields = variant
        .fields
        .iter()
        .map(|field| llvm_ty(program, &field.ty.substitute(&subst), &subst))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("{{ {} }}", fields.join(", ")))
}

pub fn closure_env_ty(program: &HirProgram, captures: &[Ty]) -> Result<String, String> {
    let mut fields = vec!["ptr".to_string()];
    for ty in captures {
        fields.push(llvm_ty(program, ty, &Subst::default())?);
    }
    Ok(format!("{{ {} }}", fields.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use saq_semantic::hir::HirProgram;

    #[test]
    fn primitive_layouts() {
        let program = HirProgram::empty();
        let subst = Subst::default();
        assert_eq!(
            layout(&program, &Ty::I64, &subst, 0).unwrap(),
            Layout::new(8, 8)
        );
        assert_eq!(
            layout(&program, &Ty::I8, &subst, 0).unwrap(),
            Layout::new(1, 1)
        );
        assert_eq!(
            layout(&program, &Ty::String, &subst, 0).unwrap(),
            Layout::new(16, 8)
        );
        assert_eq!(
            layout(
                &program,
                &Ty::Array(Box::new(Ty::I32), ArraySize::Const(3)),
                &subst,
                0
            )
            .unwrap(),
            Layout::new(12, 4)
        );
    }

    #[test]
    fn alignment_rounds_up() {
        assert_eq!(align_up(5, 8), 8);
        assert_eq!(align_up(8, 8), 8);
        assert_eq!(align_up(0, 8), 0);
    }
}
