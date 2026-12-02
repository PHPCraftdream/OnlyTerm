use crate::{attr, bound};
use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{
    parse_quote, Data, DataEnum, DataStruct, DeriveInput, Error, Fields, FieldsNamed, Ident, Result,
};

pub fn derive(input: DeriveInput) -> Result<TokenStream> {
    match &input.data {
        Data::Struct(DataStruct {
            fields: Fields::Named(fields),
            ..
        }) => derive_struct(&input, fields),
        Data::Struct(_) => Err(Error::new(
            Span::call_site(),
            "currently only structs with named fields are supported",
        )),
        Data::Enum(enumeration) => derive_enum(&input, enumeration),
        Data::Union(_) => Err(Error::new(
            Span::call_site(),
            "currently only structs and enums are supported by this derive",
        )),
    }
}

fn derive_struct(input: &DeriveInput, fields: &FieldsNamed) -> Result<TokenStream> {
    let ident = &input.ident;
    let info = attr::container_info(&input.attrs)?;
    let krate = &info.krate;
    let (impl_generics, ty_generics, _where_clause) = input.generics.split_for_impl();

    let placements = fields
        .named
        .iter()
        .map(attr::field_info)
        .collect::<Result<Vec<_>>>()?;
    // A flattened field puts its own fields in place, so it must be able to;
    // any other field only needs to become a value. (With `into` the fields
    // are not looked at at all.)
    let flattened = placements
        .iter()
        .filter(|f| info.into.is_none() && f.flatten && !f.skip)
        .map(|f| {
            let ty = &f.field.ty;
            parse_quote!(#ty: #krate::PlaceDynamic)
        })
        .collect::<Vec<syn::WherePredicate>>();
    let placements = placements
        .into_iter()
        .map(|f| f.to_dynamic())
        .collect::<Vec<_>>();

    let bound = parse_quote!(#krate::ToDynamic);
    let mut bounded_where_clause = bound::where_clause_with_bound(&input.generics, bound);
    bounded_where_clause.predicates.extend(flattened);

    let tokens = match info.into {
        Some(into) => {
            quote!(
            impl #impl_generics #krate::ToDynamic for #ident #ty_generics #bounded_where_clause {
                fn to_dynamic(&self) -> #krate::Value {
                    let target: #into = self.into();
                    target.to_dynamic()
                }
            }
            )
        }
        None => {
            quote!(
            impl #impl_generics #krate::PlaceDynamic for #ident #ty_generics #bounded_where_clause {
                fn place_dynamic(&self, place: &mut #krate::Object) {
                    #(
                        #placements
                    )*
                }
            }

            impl #impl_generics #krate::ToDynamic for #ident #ty_generics #bounded_where_clause {
                fn to_dynamic(&self) -> #krate::Value {
                use #krate::PlaceDynamic;

                let mut object = #krate::Object::default();
                self.place_dynamic(&mut object);
                #krate::Value::Object(object)
                }
            }
            )
        }
    };

    if info.debug {
        eprintln!("{}", tokens);
    }
    Ok(tokens)
}

fn derive_enum(input: &DeriveInput, enumeration: &DataEnum) -> Result<TokenStream> {
    if input.generics.lt_token.is_some() || input.generics.where_clause.is_some() {
        return Err(Error::new(
            Span::call_site(),
            "Enums with generics are not supported",
        ));
    }

    let ident = &input.ident;
    let info = attr::container_info(&input.attrs)?;
    let krate = &info.krate;

    let tokens = match info.into {
        Some(into) => {
            quote! {
                impl #krate::ToDynamic for #ident {
                    fn to_dynamic(&self) -> #krate::Value {
                        let target : #into = self.into();
                        target.to_dynamic()
                    }
                }
            }
        }
        None => {
            let variants = enumeration.variants
            .iter()
            .map(|variant| {
                let ident = &variant.ident;
                let literal = ident.to_string();
                match &variant.fields {
                    Fields::Unit => Ok(quote!(
                        Self::#ident => Value::String(#literal.to_string()),
                    )),
                    Fields::Named(fields) => {
                        // The same attributes as on the fields of a struct:
                        // `rename`, `skip`, `flatten`, `into`.
                        let infos = fields
                            .named
                            .iter()
                            .map(attr::field_info)
                            .collect::<Result<Vec<_>>>()?;
                        let var_fields = infos
                            .iter()
                            .filter(|f| !f.skip)
                            .map(|f| f.field.ident.as_ref().unwrap())
                            .collect::<Vec<_>>();
                        let rest = if infos.iter().any(|f| f.skip) {
                            quote!(..)
                        } else {
                            quote!()
                        };
                        let placements = infos
                            .iter()
                            .map(|f| {
                                let field = f.field.ident.as_ref().unwrap();
                                f.to_dynamic_from(quote!((*#field)))
                            })
                            .collect::<Vec<_>>();

                        Ok(quote!(
                            Self::#ident { #( #var_fields, )* #rest } => {
                                let mut fields = #krate::Object::default();
                                {
                                    use #krate::PlaceDynamic;
                                    let place = &mut fields;
                                    #( #placements )*
                                }

                                let mut obj = #krate::Object::default();
                                obj.insert(#literal.to_dynamic(), Value::Object(fields));
                                Value::Object(obj)
                            }
                        ))
                    }
                    Fields::Unnamed(fields) => {
                        let var_fields = fields
                            .unnamed
                            .iter()
                            .enumerate()
                            .map(|(idx, _f)| Ident::new(&format!("f{}", idx), Span::call_site()))
                            .collect::<Vec<_>>();

                        let hint = var_fields.len();

                        if hint == 1 {
                            Ok(quote!(
                                Self::#ident(f) => {
                                    let mut obj = #krate::Object::default();
                                    obj.insert(#literal.to_dynamic(), f.to_dynamic());
                                    Value::Object(obj)
                                }
                            ))
                        } else {
                            let placements = fields
                                .unnamed
                                .iter()
                                .zip(var_fields.iter())
                                .map(|(_f, ident)| {
                                    quote!(
                                        place.push(#ident.to_dynamic());
                                    )
                                })
                                .collect::<Vec<_>>();

                            Ok(quote!(
                                Self::#ident ( #( #var_fields, )* ) => {
                                    let mut place = Vec::with_capacity(#hint);

                                    #( #placements )*

                                    let mut obj = #krate::Object::default();
                                    obj.insert(#literal.to_dynamic(), Value::Array(place.into()));
                                    Value::Object(obj)
                                }
                            ))
                        }
                    }
                }
            })
            .collect::<Result<Vec<_>>>()?;

            quote! {
                impl #krate::ToDynamic for #ident {
                    fn to_dynamic(&self) -> #krate::Value {
                        use #krate::Value;
                        match self {
                            #(
                                #variants
                            )*
                        }
                    }
                }
            }
        }
    };

    if info.debug {
        eprintln!("{}", tokens);
    }
    Ok(tokens)
}
