---
tm-cli: minor
---

An Issue type in a Scheme file can give a `description_template`, such as Steps, Expected and Actual for bugs: a new Issue of that type starts its description from it unless one is given. A blank template is refused at its line. A description still equal to its type's template does not meet a Status that requires a description, so the requirement asks for what was written. The template is stored as written: an `@name` in it mentions no one, and its HTML entities are not warned of to the creator. `tm scheme show` notes which types have one and prints it for a type, with `description_template` in its JSON, and `tm prime` lists the types that have one.
