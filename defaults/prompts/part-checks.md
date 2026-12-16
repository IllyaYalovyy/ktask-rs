{{#if full_check}}
### The full check
mk4 runs `{{full_check}}` itself once the work is accepted, and sends any failure back for repair. Nobody else runs it or asks for it, whatever the project's own instructions say: it would only be done twice. While working, the developer runs just the tests that cover the change.
{{/if}}
