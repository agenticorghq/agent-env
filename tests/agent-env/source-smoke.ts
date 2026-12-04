// Real public GitHub source acquisition. Run in network-enabled CI, never native plugins/tools.
import assert from "node:assert/strict";
import { builtInCatalog as catalog } from "../../src/agent-env/default-catalog.ts";
import { Sources } from "../../src/agent-env/sources.ts";
const sources=new Sources();
try {
  for(const s of Object.values(catalog.skills) as any[]){
    if(!s.git)continue;
    const files=sources.skill(s);
    assert.ok(files.has("SKILL.md"),s.name);
    if(s.policy==="manual"){
      assert.match(files.get("SKILL.md")!.data.toString(),/disable-model-invocation: true/);
      assert.match(files.get("agents/openai.yaml")!.data.toString(),/allow_implicit_invocation: false/);
    }
    console.log("Pinned source verified:",s.name,files.size,"files");
  }
}finally{sources.close();}
