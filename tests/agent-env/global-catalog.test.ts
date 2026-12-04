import assert from "node:assert/strict";
import fs from "node:fs";
import {test} from "node:test";
import { builtInCatalog as catalog } from "../../src/agent-env/default-catalog.ts";
import {id,validateRecipe,validateSkill} from "../../src/agent-env/model.ts";

test("package.json and catalog/agent-env.yml versions stay synchronized",()=>{
  const pkg=JSON.parse(fs.readFileSync(new URL("../../package.json",import.meta.url),"utf8")) as {version:string};
  assert.match(pkg.version,/^\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/);
  assert.equal(catalog.version,pkg.version);
});

test("the entire shipped global recipe accepts the requested manual prototype skill and on-demand architecture/protocol skills",()=>{
  const c:any=catalog;
  assert.equal(c.protocol,undefined);
  assert.equal(c.architecture,undefined);
  assert.ok(c.global.skills.includes("prototype"));
  assert.ok(c.global.skills.includes("architecture-rules"));
  assert.ok(c.global.skills.includes("engineering-protocol"));
  assert.match(c.skills["architecture-rules"].files["SKILL.md"], /# Architecture Rules/);
  assert.match(c.skills["engineering-protocol"].files["SKILL.md"], /# Global Engineering Protocol/);
  assert.ok(c.global.tools.some(([b, f]: [string, string]) => b === "rg" && f === "ripgrep"));
  const skills=c.global.skills.map((name:string)=>c.skills[name]);
  assert.equal(id("prototype"),"prototype");
  assert.doesNotThrow(()=>validateRecipe({version:c.version,protocol:c.protocol??"",architecture:c.architecture??"",skills,tools:c.global.tools},true));
  assert.equal(c.skills.prototype.policy,"manual");
});
test("all catalog skills validate while unsafe identifiers and reserved aliases remain rejected",()=>{
  for(const skill of Object.values(catalog.skills))assert.doesNotThrow(()=>validateSkill(skill));
  for(const value of ["constructor","__proto__","../prototype","agent-env-local-prototype",""])
    assert.throws(()=>id(value));
});
