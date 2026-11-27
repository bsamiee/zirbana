import { backend, environment } from 'zirbana';

export default backend('studio', { environments: [environment('production')] });
